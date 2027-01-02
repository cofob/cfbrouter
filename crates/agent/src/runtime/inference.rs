//! One engine per profile, one independently cancellable task per request.
use super::{ActiveAttempt, Session, TaskEvent, scheduler_reason, send_out};
use crate::{
    engine::{ManagedEngine, send_request},
    host::{GpuCheck, activity_gate},
    storage::Control,
};
use cfbrouter_protocol::FromAgent;
use std::time::{Duration, Instant};
use tokio::sync::watch;

impl Session<'_> {
    pub(super) fn control(&self) -> Control {
        self.paths.load_control().unwrap_or(Control {
            paused: true,
            ..Control::default()
        })
    }

    pub(super) fn reject(&self, id: String, reason: &str) {
        send_out(
            &self.out_tx,
            FromAgent::Reject {
                id,
                reason: scheduler_reason(reason),
            },
        );
    }

    pub(super) fn in_use(&self, profile: &str) -> bool {
        self.active.values().any(|a| a.profile_id == profile)
    }

    pub(super) async fn offer(&mut self, id: String, profile: String, timeout_ms: u64) {
        if self.active.len() >= usize::from(self.config.max_parallelism)
            || self.active.contains_key(&id)
            || timeout_ms == 0
            || self.stop_requested
        {
            self.reject(id, "busy");
            return;
        }
        let Some(config) = self
            .config
            .profiles
            .iter()
            .find(|p| p.id == profile)
            .cloned()
        else {
            self.reject(id, "busy");
            return;
        };
        let group = &config.resource_group;
        if self.last_switch.get(group).is_some_and(|(previous, at)| {
            previous != &profile && at.elapsed() < Duration::from_secs(10)
        }) || self
            .config
            .profiles
            .iter()
            .any(|p| p.id != profile && &p.resource_group == group && self.in_use(&p.id))
        {
            self.reject(id, "busy");
            return;
        }
        for other in &self.config.profiles {
            if other.id != profile
                && &other.resource_group == group
                && let Some(mut engine) = self.engines.remove(&other.id)
            {
                engine.stop().await;
            }
        }
        let ready = self.engines.contains_key(&profile);
        let starting = self.starting.contains_key(&profile);
        let control = self.control();
        let gate = if starting {
            activity_gate(self.config, &control).await
        } else {
            let check = if ready {
                GpuCheck::WarmProfile
            } else {
                GpuCheck::ColdStart
            };
            self.monitor
                .gate(self.config, &config, &control, check)
                .await
        };
        if !gate.ready {
            self.reject(id, &gate.reason);
            return;
        }
        let (cancel_tx, _) = watch::channel(None);
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.min(7 * 86400 * 1000));
        self.active.insert(
            id.clone(),
            ActiveAttempt {
                profile_id: profile.clone(),
                deadline,
                last_renewal: Instant::now(),
                ready,
                running: false,
                cancel_at: None,
                cancel_tx,
            },
        );
        if ready {
            send_out(&self.out_tx, FromAgent::Ready { id });
        } else if !starting {
            let task_tx = self.task_tx.clone();
            let startup_id = id.clone();
            let task = tokio::spawn(async move {
                let result = ManagedEngine::start(&config)
                    .await
                    .map(Box::new)
                    .map_err(|error| error.to_string());
                let _ = task_tx
                    .send(TaskEvent::EngineReady {
                        id: startup_id,
                        profile_id: config.id,
                        result,
                    })
                    .await;
            });
            self.starting.insert(profile, (id, task));
        }
    }

    pub(super) async fn run(&mut self, id: String, payload: String) {
        let control = self.control();
        let gate = activity_gate(self.config, &control).await;
        let Some(attempt) = self.active.get_mut(&id) else {
            self.interrupt(id, "interrupted");
            return;
        };
        if attempt.running {
            return;
        }
        if !attempt.ready || !gate.ready || Instant::now() >= attempt.deadline {
            self.cancel_one(&id);
            return;
        }
        let profile = self
            .config
            .profiles
            .iter()
            .find(|p| p.id == attempt.profile_id)
            .expect("accepted profile belongs to this session")
            .clone();
        let deadline = attempt.deadline;
        let cancel_rx = attempt.cancel_tx.subscribe();
        attempt.running = true;
        let task_tx = self.task_tx.clone();
        let out_tx = self.out_tx.clone();
        tokio::spawn(async move {
            let result = send_request(&profile, &id, payload, deadline, cancel_rx, out_tx).await;
            let _ = task_tx
                .send(TaskEvent::RequestFinished { id, result })
                .await;
        });
    }

    pub(super) fn interrupt(&self, id: String, reason: &str) {
        send_out(
            &self.out_tx,
            FromAgent::Interrupted {
                id,
                reason: reason.to_owned(),
            },
        );
    }

    pub(super) async fn task_finished(&mut self, event: TaskEvent) {
        match event {
            TaskEvent::EngineReady {
                id,
                profile_id,
                result,
            } => {
                if self
                    .starting
                    .get(&profile_id)
                    .is_none_or(|(current, _)| *current != id)
                {
                    if let Ok(mut engine) = result {
                        engine.stop().await;
                    }
                    return;
                }
                self.starting.remove(&profile_id);
                self.engine_ready(profile_id, result).await;
            }
            TaskEvent::RequestFinished { id, result } => {
                if let Some(attempt) = self.active.remove(&id) {
                    let profile = attempt.profile_id;
                    if result != "done" && !self.in_use(&profile) {
                        if let Some(mut engine) = self.engines.remove(&profile) {
                            engine.stop().await;
                        }
                    } else if let Some(engine) = self.engines.get_mut(&profile) {
                        engine.last_used = Instant::now();
                    }
                }
            }
        }
        self.heartbeat();
    }

    async fn engine_ready(
        &mut self,
        profile_id: String,
        result: Result<Box<ManagedEngine>, String>,
    ) {
        let gate = activity_gate(self.config, &self.control()).await;
        let waiters: Vec<_> = self
            .active
            .iter()
            .filter(|(_, a)| a.profile_id == profile_id && !a.ready)
            .map(|(id, _)| id.clone())
            .collect();
        for id in waiters {
            let attempt = self.active.get_mut(&id).expect("pending offer");
            if result.is_err() {
                self.active.remove(&id);
                self.interrupt(id, "startup_failed");
            } else if !gate.ready || Instant::now() >= attempt.deadline {
                self.active.remove(&id);
                self.reject(id, &gate.reason);
            } else {
                attempt.ready = true;
                send_out(&self.out_tx, FromAgent::Ready { id });
            }
        }
        if let Ok(mut engine) = result {
            if !self.in_use(&profile_id) {
                engine.stop().await;
                return;
            }
            let profile = self
                .config
                .profiles
                .iter()
                .find(|p| p.id == profile_id)
                .expect("known profile");
            self.engines.insert(profile_id.clone(), *engine);
            self.last_switch
                .insert(profile.resource_group.clone(), (profile_id, Instant::now()));
        }
    }
}
