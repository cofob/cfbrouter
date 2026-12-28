use crate::{App, hub::Reservation, store::Job};
use anyhow::{Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cfbrouter_protocol::FromAgent as Event;
use chrono::{TimeDelta, Utc};
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};
use tokio::time::{self, Duration};
use uuid::Uuid;

pub async fn scheduler(app: App) {
    let mut waiting = HashMap::new();
    loop {
        if let Err(e) = tick(&app, &mut waiting).await {
            tracing::warn!(error=%e,"scheduler tick failed");
        }
        time::sleep(Duration::from_millis(250)).await;
    }
}

async fn tick(app: &App, waiting: &mut HashMap<Uuid, Instant>) -> Result<()> {
    let now = Utc::now();
    let mut threads = HashSet::new();
    let mut candidates = Vec::new();
    let mut jobs = app.store.jobs(false).await?;
    jobs.sort_by_key(|j| j.accepted_at);
    for mut j in jobs {
        if j.process_before <= now {
            j.finish("expired", Some("deadline exceeded"));
            app.store.save(&mut j, None).await?;
            continue;
        }
        let blocked =
            j.operation == "chat.completions" && !threads.insert((j.app_id.clone(), j.thread_id));
        if j.lease_until.is_some_and(|t| t <= now) {
            j.retry("lost lease", true);
            app.store.save(&mut j, None).await?;
        } else if !blocked && j.status == "queued" && j.retry_after.is_none_or(|t| t <= now) {
            candidates.push(j);
        }
    }
    candidates.sort_by_key(|j| j.process_before);
    let mut next_waiting = HashMap::new();
    for mut job in candidates {
        let thread =
            (job.operation == "chat.completions").then_some((job.app_id.as_str(), job.thread_id));
        let since = waiting.remove(&job.generation).unwrap_or_else(Instant::now);
        let prefer_cache = since.elapsed() < Duration::from_secs(10)
            && job.process_before > now + TimeDelta::seconds(10);
        let Some(slot) = app
            .hub
            .reserve(&job.model, &job.operation, false, thread, prefer_cache)
        else {
            next_waiting.insert(job.generation, since);
            continue;
        };
        job.status = "leased".into();
        job.attempt_id = Some(slot.id.clone());
        job.attempts += 1;
        job.lease_until = Some(Utc::now() + TimeDelta::seconds(30));
        job.reason = None;
        if app.store.save(&mut job, None).await? && job.status == "leased" {
            tokio::spawn(attempt(app.clone(), job, slot));
        }
    }
    *waiting = next_waiting;
    Ok(())
}

async fn attempt(app: App, mut job: Job, mut slot: Reservation) {
    if let Err(e) = execute(&app, &mut job, &mut slot).await {
        tracing::warn!(id=%job.request_id,error=%e,"attempt interrupted");
        if let Ok(Some(mut current)) = app.store.get(&job.key()).await
            && current.attempt_id.as_ref() == Some(&slot.id)
            && current.finished_at.is_none()
        {
            current.retry("agent unavailable", true);
            let _ = app.store.save(&mut current, None).await;
        }
    }
}

async fn execute(app: &App, j: &mut Job, slot: &mut Reservation) -> Result<()> {
    let remaining = (j.process_before - Utc::now()).num_milliseconds();
    slot.offer(u64::try_from(remaining)?)?;
    let mut check = time::interval(Duration::from_millis(500));
    let mut status = None;
    let mut body = Vec::new();
    loop {
        tokio::select! {
            _=check.tick()=>{
                let Some(current)=app.store.get(&j.key()).await? else{return Ok(())};
                if current.finished_at.is_some()||current.sequence!=j.sequence{return Ok(());}
                if j.lease_until.is_some_and(|t|t<Utc::now()+TimeDelta::seconds(25)){
                    j.lease_until=Some(Utc::now()+TimeDelta::seconds(30));
                    if !app.store.save(j,None).await?||j.finished_at.is_some(){return Ok(());}
                    slot.renew()?;
                }
            }
            event=slot.events.recv()=>match event{
                Some(Event::Ready{..}) if j.status=="leased"=>{
                    j.status="running".into();
                    if !app.store.save(j,None).await?||j.finished_at.is_some(){return Ok(());}
                    slot.run(app.store.body(&j.key()).await?)?;
                }
                Some(Event::Start{status:code,..}) if j.status=="running"&&status.is_none()=>status=Some(code),
                Some(Event::Chunk{data,..}) if status.is_some()=>{
                    body.extend(STANDARD.decode(&data)?);
                    if body.len()>4*1024*1024 {
                        j.finish("failed",Some("response_too_large"));
                        app.store.save(j,None).await?;
                        return Ok(());
                    }
                }
                Some(Event::Done{..})=>{
                    let code=status.ok_or_else(||anyhow::anyhow!("missing response status"))?;
                    let response=if (200..300).contains(&code){
                        ensure!(serde_json::from_slice::<serde_json::Value>(&body)?.is_object(),"invalid upstream JSON");
                        j.finish("succeeded",None);
                        Some(std::str::from_utf8(&body)?)
                    }else{
                        if code>=500 || code==429 {j.retry("engine unavailable",true);}
                        else{j.finish("failed",Some("engine rejected request"));}
                        None
                    };
                    if app.store.save(j,response).await?{
                        let affinity=(j.status=="succeeded").then(||(j.app_id.clone(),j.thread_id));
                        slot.complete(affinity);
                    }
                    return Ok(());
                }
                Some(Event::Reject{..})=>{
                    j.retry("profile busy",false);
                    app.store.save(j,None).await?;
                    slot.complete(None);
                    return Ok(());
                }
                Some(Event::Interrupted{reason,..})=>{
                    let charge=!matches!(reason.as_str(),"user_active"|"paused"|"stop_now"|"busy"|"interrupted");
                    j.retry(if charge{"engine interrupted"}else{"user active"},charge);
                    app.store.save(j,None).await?;
                    slot.complete(None);
                    return Ok(());
                }
                _=>bail!("agent disconnected or unexpected event"),
            }
        }
    }
}
