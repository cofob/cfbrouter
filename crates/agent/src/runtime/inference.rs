//! Handle offers and run the local engine without blocking the socket reader during startup or generation.
use super::{ActiveAttempt, Session, TaskEvent, scheduler_reason, send_out};
use crate::{
    engine::{ManagedEngine, send_request},
    host::GpuCheck,
    storage::Control,
};
use cfbrouter_protocol::FromAgent;
use std::time::{Duration, Instant};
use tokio::sync::watch;

impl Session<'_> {
    fn reject(&self, id: String, reason: &str) {
        send_out(
            &self.out_tx,
            FromAgent::Reject {
                id,
                reason: scheduler_reason(reason),
            },
        );
    }

    pub(super) async fn offer(&mut self, id: String, profile: String, timeout_ms: u64) {
        if self.active.is_some() || timeout_ms == 0 || self.stop_requested {
            self.reject(id, "busy");
            return;
        }
        let Some(profile_config) = self
            .config
            .profiles
            .iter()
            .find(|candidate| candidate.id == profile)
            .cloned()
        else {
            self.reject(id, "busy");
            return;
        };
        let group = &profile_config.resource_group;
        if self.last_switch.get(group).is_some_and(|(previous, at)| {
            previous != &profile && at.elapsed() < Duration::from_secs(10)
        }) {
            self.reject(id, "busy");
            return;
        }
        // Only a completed profile can be in this map. A running attempt
        // owns its engine until the HTTP response finishes.
        for other in &self.config.profiles {
            if other.id != profile
                && &other.resource_group == group
                && let Some(mut engine) = self.engines.remove(&other.id)
            {
                engine.stop().await;
            }
        }
        let control = self.paths.load_control().unwrap_or(Control {
            paused: true,
            ..Control::default()
        });
        let gpu_check = if self.engines.contains_key(&profile) {
            GpuCheck::WarmProfile
        } else {
            GpuCheck::ColdStart
        };
        self.gate = self
            .monitor
            .gate(self.config, &profile_config, &control, gpu_check)
            .await;
        if !self.gate.ready {
            self.reject(id, &self.gate.reason);
            return;
        }
        let (cancel_tx, _) = watch::channel(None);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.min(7 * 86400 * 1000));
        let mut attempt = ActiveAttempt {
            id: id.clone(),
            profile_id: profile.clone(),
            deadline,
            last_renewal: Instant::now(),
            ready: false,
            running: false,
            cancel_at: None,
            cancel_tx,
            start_task: None,
        };
        if self.engines.contains_key(&profile) {
            attempt.ready = true;
            send_out(&self.out_tx, FromAgent::Ready { id: id.clone() });
        } else {
            let task_tx = self.task_tx.clone();
            let profile_for_task = profile_config;
            let offer_id = id.clone();
            attempt.start_task = Some(tokio::spawn(async move {
                let result = ManagedEngine::start(&profile_for_task)
                    .await
                    .map_err(|error| error.to_string());
                let _ = task_tx
                    .send(TaskEvent::EngineReady {
                        id: offer_id,
                        profile_id: profile_for_task.id.clone(),
                        result,
                    })
                    .await;
            }));
        }
        self.active = Some(attempt);
    }
    pub(super) async fn run(&mut self, id: String, payload: String) {
        let Some(attempt) = self.active.as_mut().filter(|attempt| attempt.id == id) else {
            send_out(
                &self.out_tx,
                FromAgent::Interrupted {
                    id,
                    reason: "interrupted".to_owned(),
                },
            );
            return;
        };
        if !attempt.ready || attempt.running {
            send_out(
                &self.out_tx,
                FromAgent::Interrupted {
                    id,
                    reason: "interrupted".to_owned(),
                },
            );
            return;
        }
        let control = self.paths.load_control().unwrap_or(Control {
            paused: true,
            ..Control::default()
        });
        let profile_config = self
            .config
            .profiles
            .iter()
            .find(|profile| profile.id == attempt.profile_id)
            .cloned();
        let Some(profile_config) = profile_config else {
            send_out(
                &self.out_tx,
                FromAgent::Interrupted {
                    id,
                    reason: "interrupted".to_owned(),
                },
            );
            self.active = None;
            return;
        };
        self.gate = self
            .monitor
            .gate(self.config, &profile_config, &control, GpuCheck::Disabled)
            .await;
        if !self.gate.ready {
            let reason = scheduler_reason(&self.gate.reason);
            send_out(
                &self.out_tx,
                FromAgent::Interrupted {
                    id,
                    reason: reason.clone(),
                },
            );
            if let Some(mut engine) = self.engines.remove(&profile_config.id) {
                engine.stop().await;
            }
            self.active = None;
            return;
        }
        let Some(mut engine) = self.engines.remove(&profile_config.id) else {
            send_out(
                &self.out_tx,
                FromAgent::Interrupted {
                    id,
                    reason: "interrupted".to_owned(),
                },
            );
            self.active = None;
            return;
        };
        let deadline = attempt.deadline;
        let cancel_rx = attempt.cancel_tx.subscribe();
        attempt.running = true;
        let task_tx = self.task_tx.clone();
        let out_tx = self.out_tx.clone();
        let offer_id = id.clone();
        tokio::spawn(async move {
            let result = send_request(
                &profile_config,
                &mut engine,
                &offer_id,
                payload,
                deadline,
                cancel_rx,
                out_tx,
            )
            .await;
            let _ = task_tx
                .send(TaskEvent::RequestFinished {
                    id: offer_id,
                    engine,
                    result,
                })
                .await;
        });
    }
    pub(super) async fn task_finished(&mut self, event: TaskEvent) {
        match event {
            TaskEvent::EngineReady {
                id,
                profile_id,
                result,
            } => {
                self.engine_ready(id, profile_id, result).await;
            }
            TaskEvent::RequestFinished {
                id,
                mut engine,
                result,
            } => {
                if self.active.as_ref().is_none_or(|a| a.id != id) {
                    engine.stop().await;
                    return;
                }
                if result == "done" {
                    engine.last_used = Instant::now();
                    self.engines.insert(engine.profile_id.clone(), engine);
                } else {
                    engine.stop().await;
                }
                self.active = None;
                self.heartbeat();
            }
        }
    }

    async fn engine_ready(
        &mut self,
        id: String,
        profile_id: String,
        result: std::result::Result<ManagedEngine, String>,
    ) {
        let Some(attempt) = self
            .active
            .as_mut()
            .filter(|a| a.id == id && a.profile_id == profile_id)
        else {
            if let Ok(mut engine) = result {
                engine.stop().await;
            }
            return;
        };
        attempt.start_task = None;
        let Ok(mut engine) = result else {
            self.active = None;
            send_out(
                &self.out_tx,
                FromAgent::Interrupted {
                    id,
                    reason: "startup_failed".to_owned(),
                },
            );
            return;
        };
        let control = self.paths.load_control().unwrap_or(Control {
            paused: true,
            ..Control::default()
        });
        let Some(profile) = self.config.profiles.iter().find(|p| p.id == profile_id) else {
            engine.stop().await;
            self.active = None;
            self.reject(id, "busy");
            return;
        };
        let gate = self
            .monitor
            .gate(self.config, profile, &control, GpuCheck::Disabled)
            .await;
        if !gate.ready || Instant::now() >= attempt.deadline {
            engine.stop().await;
            self.active = None;
            self.reject(id, &gate.reason);
            return;
        }
        self.engines.insert(profile_id.clone(), engine);
        self.last_switch
            .insert(profile.resource_group.clone(), (profile_id, Instant::now()));
        attempt.ready = true;
        send_out(&self.out_tx, FromAgent::Ready { id });
    }
}
