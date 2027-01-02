use crate::{
    App,
    api::{Error, bearer},
};
use axum::{
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::HeaderMap,
    response::Response,
};
use cfbrouter_protocol::{FromAgent as Event, Profile, ToAgent as Command};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, time};
use uuid::Uuid;

#[derive(Default, Clone)]
pub struct Hub(Arc<Mutex<HashMap<String, Peer>>>);

struct Peer {
    name: String,
    profiles: Vec<Profile>,
    max_parallelism: u8,
    idle: bool,
    last: Instant,
    warm: Vec<String>,
    reason: String,
    commands: mpsc::Sender<Command>,
    slots: HashMap<String, Slot>,
    affinity: HashMap<String, (String, Uuid)>,
}

struct Slot {
    group: String,
    profile: String,
    events: Option<mpsc::Sender<Event>>,
    cancelled: Option<Instant>,
}

pub struct Reservation {
    pub id: String,
    pub profile: String,
    pub events: mpsc::Receiver<Event>,
    commands: mpsc::Sender<Command>,
    hub: Hub,
    agent: String,
    started: bool,
}

impl Peer {
    fn has_capacity(&self, profile: &Profile) -> bool {
        self.slots.len() < usize::from(self.max_parallelism)
            && self
                .slots
                .values()
                .all(|slot| slot.group != profile.resource_group || slot.profile == profile.id)
    }

    fn ready(&self) -> bool {
        self.idle && self.last.elapsed() < Duration::from_secs(15)
    }
}

impl Hub {
    pub fn overview(&self) -> Vec<Value> {
        self.0.lock().unwrap().iter().map(|(id,p)|json!({
            "id":id,"name":p.name,"profiles":p.profiles,"warm":p.warm,"idle":p.ready(),"reason":p.reason,
            "busy":p.slots.len(),"max_parallelism":p.max_parallelism
        })).collect()
    }
    pub fn models(&self, allowed: &[String]) -> Vec<Value> {
        let peers = self.0.lock().unwrap();
        allowed.iter().map(|name|{
            let mut available=false;
            let mut operations=std::collections::BTreeSet::new();
            for p in peers.values(){
                for profile in &p.profiles{
                    if &profile.model==name{
                        operations.insert(&profile.operation);
                        available|=p.ready()&&p.has_capacity(profile);
                    }
                }
            }
            json!({"id":name,"object":"model","created":0,"owned_by":"cfbrouter","available":available,"operations":operations})
        }).collect()
    }
    pub fn reserve(
        &self,
        model: &str,
        operation: &str,
        stream: bool,
        thread: Option<(&str, Uuid)>,
        wait_for_cache: bool,
    ) -> Option<Reservation> {
        let mut peers = self.0.lock().unwrap();
        let mut best = None;
        let mut high = 0;
        let mut cached_host_busy = false;
        for (agent, p) in peers
            .iter()
            .filter(|(_, p)| p.last.elapsed() < Duration::from_secs(15))
        {
            for profile in &p.profiles {
                if profile.model != model
                    || profile.operation != operation
                    || stream && !profile.streaming
                {
                    continue;
                }
                let warm = p.warm.contains(&profile.id);
                let cached = thread.is_some_and(|(app, tid)| {
                    p.affinity
                        .get(&profile.id)
                        .is_some_and(|(a, t)| a == app && *t == tid)
                });
                if !p.has_capacity(profile) {
                    cached_host_busy |= warm && cached;
                    continue;
                }
                if !p.idle {
                    continue;
                }
                let score = if warm && cached {
                    3
                } else if warm {
                    2
                } else {
                    1
                };
                if score > high {
                    high = score;
                    best = Some((agent.clone(), profile.clone()));
                }
            }
        }
        if wait_for_cache && cached_host_busy && high < 3 {
            return None;
        }
        let (agent, profile) = best?;
        let p = peers.get_mut(&agent)?;
        let (tx, rx) = mpsc::channel(128);
        let id = Uuid::new_v4().to_string();
        p.slots.insert(
            id.clone(),
            Slot {
                group: profile.resource_group,
                profile: profile.id.clone(),
                events: Some(tx),
                cancelled: None,
            },
        );
        Some(Reservation {
            id,
            events: rx,
            profile: profile.id,
            agent,
            commands: p.commands.clone(),
            hub: self.clone(),
            started: false,
        })
    }
}

impl Reservation {
    pub fn offer(&mut self, timeout_ms: u64) -> anyhow::Result<()> {
        self.commands.try_send(Command::Offer {
            id: self.id.clone(),
            profile: self.profile.clone(),
            timeout_ms,
        })?;
        self.started = true;
        Ok(())
    }
    pub fn run(&self, payload: String) -> anyhow::Result<()> {
        self.commands.try_send(Command::Run {
            id: self.id.clone(),
            payload,
        })?;
        Ok(())
    }
    pub fn renew(&self) -> anyhow::Result<()> {
        self.commands.try_send(Command::Renew {
            id: self.id.clone(),
        })?;
        Ok(())
    }
    pub fn complete(&mut self, thread: Option<(String, Uuid)>) {
        let _ = self.commands.try_send(Command::Ack {
            id: self.id.clone(),
        });
        self.started = false;
        if let Some(p) = self.hub.0.lock().unwrap().get_mut(&self.agent)
            && p.slots.contains_key(&self.id)
        {
            if let Some(t) = thread {
                if !p.warm.contains(&self.profile) {
                    p.warm.push(self.profile.clone());
                }
                p.affinity.insert(self.profile.clone(), t);
            } else {
                p.affinity.remove(&self.profile);
            }
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut peers = self.hub.0.lock().unwrap();
        let Some(p) = peers.get_mut(&self.agent) else {
            return;
        };
        let Some(slot) = p.slots.get_mut(&self.id) else {
            return;
        };
        if slot.cancelled.is_some() {
            return;
        }
        if self.started {
            let _ = self.commands.try_send(Command::Cancel {
                id: self.id.clone(),
            });
            slot.cancelled = Some(Instant::now());
        } else {
            p.slots.remove(&self.id);
        }
    }
}

pub async fn upgrade(
    State(app): State<App>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, Error> {
    let token = bearer(&headers)?.to_owned();
    let agent = app
        .auth
        .agent(&token)
        .await
        .map_err(|_| Error::unauthorized())?;
    Ok(ws
        .max_message_size(12 * 1024 * 1024)
        .on_upgrade(move |socket| session(app, socket, agent, token)))
}

fn dispatch(p: &mut Peer, event: Event) -> bool {
    let id = match &event {
        Event::Hello { .. } => return false,
        Event::Heartbeat { idle, warm, reason } => {
            p.idle = *idle;
            p.warm.clone_from(warm);
            p.reason.clone_from(reason);
            p.last = Instant::now();
            p.affinity.retain(|id, _| warm.contains(id));
            return true;
        }
        Event::Ready { id }
        | Event::Start { id, .. }
        | Event::Chunk { id, .. }
        | Event::Done { id }
        | Event::Reject { id, .. }
        | Event::Interrupted { id, .. } => id,
    };
    let Some(slot) = p.slots.get_mut(id) else {
        return true;
    };
    if slot.cancelled.is_some() {
        if matches!(
            event,
            Event::Done { .. } | Event::Reject { .. } | Event::Interrupted { .. }
        ) {
            p.slots.remove(id);
        }
        return true;
    }
    // A stalled stream must not disconnect unrelated requests on this socket.
    let id = id.clone();
    let terminal = matches!(
        event,
        Event::Done { .. } | Event::Reject { .. } | Event::Interrupted { .. }
    );
    if let Some(tx) = &slot.events
        && tx.try_send(event).is_err()
    {
        if terminal {
            p.slots.remove(&id);
        } else {
            slot.events = None;
            slot.cancelled = Some(Instant::now());
            let _ = p.commands.try_send(Command::Cancel { id });
        }
    }
    true
}

async fn session(app: App, mut socket: WebSocket, id: String, token: String) {
    let Ok(Some(Ok(Message::Text(first)))) =
        time::timeout(Duration::from_secs(10), socket.recv()).await
    else {
        return;
    };
    let Ok(Event::Hello {
        profiles,
        name,
        max_parallelism,
    }) = serde_json::from_str(&first)
    else {
        return;
    };
    let (tx, mut rx) = mpsc::channel(64);
    {
        let mut peers = app.hub.0.lock().unwrap();
        if peers.contains_key(&id) {
            return;
        }
        peers.insert(
            id.clone(),
            Peer {
                name,
                profiles,
                max_parallelism: max_parallelism.clamp(1, cfbrouter_protocol::MAX_PARALLELISM),
                idle: false,
                last: Instant::now(),
                warm: vec![],
                reason: "connecting".into(),
                commands: tx,
                slots: HashMap::new(),
                affinity: HashMap::new(),
            },
        );
    }
    let mut tick = time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            _=tick.tick()=>{
                if app.auth.agent(&token).await.is_err(){break;}
                let mut peers=app.hub.0.lock().unwrap();
                let Some(p)=peers.get_mut(&id) else{break};
                if p.last.elapsed()>Duration::from_secs(30){break;}
                p.slots.retain(|_,s|s.cancelled.is_none_or(|t|t.elapsed()<Duration::from_secs(30)));
            }
            cmd=rx.recv()=>{
                let Some(cmd)=cmd else{break};
                let Ok(text)=serde_json::to_string(&cmd) else{break};
                if !matches!(time::timeout(Duration::from_secs(5),socket.send(Message::Text(text.into()))).await,Ok(Ok(()))){break;}
            }
            msg=socket.recv()=>{
                match msg{
                    Some(Ok(Message::Text(text)))=>{
                        let Ok(event)=serde_json::from_str(&text) else{break};
                        if !app.hub.0.lock().unwrap().get_mut(&id).is_some_and(|p|dispatch(p,event)){break;}
                    }
                    Some(Ok(Message::Ping(_)|Message::Pong(_)))=>(),
                    _=>break,
                }
            }
        }
    }
    app.hub.0.lock().unwrap().remove(&id);
}

#[cfg(test)]
mod tests;
