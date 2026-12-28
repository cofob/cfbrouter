use crate::{
    App,
    api::{self, Api, Error},
    hub::Reservation,
};
use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cfbrouter_protocol::FromAgent as Event;
use redis::AsyncCommands;
use std::convert::Infallible;
use tokio::{
    sync::mpsc,
    time::{self, Duration, Instant},
};
use tokio_stream::wrappers::ReceiverStream;

pub async fn chat(State(app): State<App>, h: HeaderMap, input: String) -> Api<Response> {
    direct(app, h, input, "chat.completions").await
}
pub async fn embeddings(State(app): State<App>, h: HeaderMap, input: String) -> Api<Response> {
    direct(app, h, input, "embeddings").await
}

async fn direct(app: App, h: HeaderMap, input: String, op: &str) -> Api<Response> {
    let access = api::access(&app, &h, "inference:direct").await?;
    let payload =
        api::validate(&input, op).map_err(|_| Error(StatusCode::BAD_REQUEST, "invalid_request"))?;
    if !access.models.contains(&payload.model) {
        return Err(Error::missing());
    }
    let result = run(&app, input, op, &payload).await;
    if result.is_err() {
        let _ = app
            .store
            .0
            .clone()
            .hincr::<_, _, _, usize>("cfb:stats", "direct_failed", 1)
            .await;
    }
    let _ = app
        .store
        .0
        .clone()
        .hincr::<_, _, _, usize>("cfb:stats", "direct", 1)
        .await;
    result
}

async fn event(
    slot: &mut Reservation,
    deadline: Instant,
    renew: &mut time::Interval,
) -> Api<Event> {
    loop {
        tokio::select! {
            e=slot.events.recv()=>return e.ok_or_else(Error::engine),
            ()=time::sleep_until(deadline)=>return Err(Error(StatusCode::GATEWAY_TIMEOUT,"engine_timeout")),
            _=renew.tick()=>slot.renew().map_err(|_|Error::engine())?,
        }
    }
}

async fn run(app: &App, input: String, op: &str, payload: &api::Payload) -> Api<Response> {
    let mut slot = app
        .hub
        .reserve(&payload.model, op, payload.stream, None, false)
        .ok_or_else(Error::busy)?;
    let startup = Instant::now() + app.startup;
    let deadline = startup + Duration::from_secs(600);
    slot.offer((app.startup.as_secs() + 600) * 1000)?;
    let mut renew = time::interval(Duration::from_secs(5));
    match event(&mut slot, startup, &mut renew).await {
        Ok(Event::Ready { .. }) => slot.run(input)?,
        Ok(Event::Reject { .. } | Event::Interrupted { .. }) => {
            slot.complete(None);
            return Err(Error::busy());
        }
        Err(Error(StatusCode::GATEWAY_TIMEOUT, _)) => {
            return Err(Error(StatusCode::GATEWAY_TIMEOUT, "engine_start_timeout"));
        }
        _ => return Err(Error::engine()),
    }
    let Event::Start { status, .. } = event(&mut slot, deadline, &mut renew).await? else {
        return Err(Error::engine());
    };
    let status = StatusCode::from_u16(status).map_err(|_| Error::engine())?;
    if status.is_success() && payload.stream {
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(stream(slot, tx, deadline));
        return Ok((
            [
                ("content-type", "text/event-stream"),
                ("x-accel-buffering", "no"),
                ("cache-control", "no-store"),
            ],
            Body::from_stream(ReceiverStream::new(rx)),
        )
            .into_response());
    }
    let mut body = Vec::new();
    loop {
        match event(&mut slot, deadline, &mut renew).await? {
            Event::Chunk { data, .. } => {
                body.extend(STANDARD.decode(&data).map_err(|_| Error::engine())?);
                if body.len() > 4 * 1024 * 1024 {
                    return Err(Error::engine());
                }
            }
            Event::Done { .. } => {
                slot.complete(None);
                if !status.is_success() {
                    return Err(Error(
                        if status.is_client_error() {
                            status
                        } else {
                            StatusCode::BAD_GATEWAY
                        },
                        "engine_rejected_request",
                    ));
                }
                if !serde_json::from_slice::<serde_json::Value>(&body).is_ok_and(|v| v.is_object())
                {
                    return Err(Error::engine());
                }
                return Ok((status, [("content-type", "application/json")], body).into_response());
            }
            _ => return Err(Error::engine()),
        }
    }
}

async fn stream(
    mut slot: Reservation,
    tx: mpsc::Sender<Result<Bytes, Infallible>>,
    deadline: Instant,
) {
    let mut renew = time::interval(Duration::from_secs(5));
    loop {
        let msg = tokio::select! {
            ()=tx.closed()=>return,
            ()=time::sleep_until(deadline)=>break,
            _=renew.tick()=>{if slot.renew().is_err(){break;}continue},
            e=slot.events.recv()=>e,
        };
        match msg {
            Some(Event::Chunk { data, .. }) => {
                let Ok(bytes) = STANDARD.decode(data) else {
                    break;
                };
                if !matches!(
                    time::timeout(Duration::from_secs(10), tx.send(Ok(bytes.into()))).await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
            Some(Event::Done { .. }) => {
                slot.complete(None);
                return;
            }
            _ => break,
        }
    }
    let _=tx.try_send(Ok(Bytes::from_static(b"data: {\"error\":{\"message\":\"stream interrupted\",\"type\":\"server_error\",\"param\":null,\"code\":\"stream_interrupted\"}}\n\n")));
}
