use super::*;

fn register(hub: &Hub, agent: &str, cached: Option<Uuid>) -> mpsc::Receiver<Command> {
    let (commands, rx) = mpsc::channel(10);
    let mut peer = Peer {
        name: agent.into(),
        profiles: vec![Profile {
            id: "p".into(),
            model: "test".into(),
            operation: "chat.completions".into(),
            streaming: true,
            resource_group: "gpu".into(),
        }],
        max_parallelism: 1,
        idle: true,
        last: Instant::now(),
        warm: Vec::new(),
        reason: String::new(),
        commands,
        slots: HashMap::new(),
        affinity: HashMap::new(),
    };
    if let Some(thread) = cached {
        peer.warm.push("p".into());
        peer.affinity.insert("p".into(), ("app".into(), thread));
    }
    hub.0.lock().unwrap().insert(agent.into(), peer);
    rx
}

#[test]
fn wait_for_busy_cache_then_fall_back_to_another_host() {
    let hub = Hub::default();
    let tid = Uuid::new_v4();
    let _warm = register(&hub, "warm", Some(tid));
    let _cold = register(&hub, "cold", None);
    let thread = Some(("app", tid));
    let warm = hub
        .reserve("test", "chat.completions", false, thread, true)
        .unwrap();
    assert_eq!(warm.agent, "warm");
    assert!(
        hub.reserve("test", "chat.completions", false, thread, true)
            .is_none()
    );
    let other = hub
        .reserve(
            "test",
            "chat.completions",
            false,
            Some(("other", tid)),
            true,
        )
        .unwrap();
    assert_eq!(other.agent, "cold");
    drop(other);
    let fallback = hub
        .reserve("test", "chat.completions", false, thread, false)
        .unwrap();
    assert_eq!(fallback.agent, "cold");
}

#[test]
fn disconnect_holds_slot_until_interruption_is_confirmed() {
    let hub = Hub::default();
    let mut rx = register(&hub, "pc", None);
    let mut slot = hub
        .reserve("test", "chat.completions", true, None, false)
        .unwrap();
    let id = slot.id.clone();
    slot.offer(1000).unwrap();
    drop(slot);
    assert!(matches!(rx.try_recv().unwrap(), Command::Offer { .. }));
    assert!(matches!(rx.try_recv().unwrap(),Command::Cancel{id:cancelled} if cancelled==id));
    assert!(
        hub.reserve("test", "chat.completions", true, None, false)
            .is_none()
    );
    {
        let mut peers = hub.0.lock().unwrap();
        let pc = peers.get_mut("pc").unwrap();
        assert!(dispatch(
            pc,
            Event::Interrupted {
                id,
                reason: "cancelled".into()
            }
        ));
    }
    assert!(
        hub.reserve("test", "chat.completions", true, None, false)
            .is_some()
    );
}

#[test]
fn stale_or_busy_pc_cannot_run_direct_requests() {
    let hub = Hub::default();
    let _rx = register(&hub, "pc", None);
    hub.0.lock().unwrap().get_mut("pc").unwrap().last -= Duration::from_secs(31);
    assert!(
        hub.reserve("test", "chat.completions", true, None, false)
            .is_none()
    );
    let _rx = register(&hub, "pc", None);
    hub.0.lock().unwrap().get_mut("pc").unwrap().idle = false;
    assert!(
        hub.reserve("test", "chat.completions", true, None, false)
            .is_none()
    );
}

#[test]
fn parallel_slots_share_one_profile_and_isolate_groups_and_events() {
    let hub = Hub::default();
    let _commands = register(&hub, "pc", None);
    {
        let mut peers = hub.0.lock().unwrap();
        let pc = peers.get_mut("pc").unwrap();
        pc.max_parallelism = 2;
        for (model, group) in [("other", "gpu"), ("cpu", "cpu")] {
            pc.profiles.push(Profile {
                id: model.into(),
                model: model.into(),
                resource_group: group.into(),
                ..pc.profiles[0].clone()
            });
        }
    }
    let reserve = |name| hub.reserve(name, "chat.completions", false, None, false);
    let mut first = reserve("test").unwrap();
    assert!(reserve("other").is_none());
    assert!(reserve("cpu").is_some());
    let mut second = reserve("test").unwrap();
    assert!(reserve("test").is_none());
    assert!(reserve("cpu").is_none());
    assert_eq!(hub.models(&["test".into()])[0]["available"], false);
    assert!(dispatch(
        hub.0.lock().unwrap().get_mut("pc").unwrap(),
        Event::Ready {
            id: second.id.clone()
        }
    ));
    assert!(first.events.try_recv().is_err());
    assert!(matches!(second.events.try_recv(),Ok(Event::Ready {id}) if id==second.id));
    drop(first);
    assert!(reserve("test").is_some());
    assert!(reserve("other").is_none());
}

#[test]
fn legacy_hello_is_serial() {
    let event: Event =
        serde_json::from_str(r#"{"type":"hello","profiles":[],"name":"old"}"#).unwrap();
    assert!(matches!(
        event,
        Event::Hello {
            max_parallelism: 1,
            ..
        }
    ));
}

#[test]
fn stalled_consumer_only_cancels_its_own_request() {
    let hub = Hub::default();
    let mut commands = register(&hub, "pc", None);
    hub.0.lock().unwrap().get_mut("pc").unwrap().max_parallelism = 2;
    let reserve = || {
        hub.reserve("test", "chat.completions", true, None, false)
            .unwrap()
    };
    let stalled = reserve();
    let mut other = reserve();
    let mut peers = hub.0.lock().unwrap();
    let pc = peers.get_mut("pc").unwrap();
    for _ in 0..=128 {
        assert!(dispatch(
            pc,
            Event::Chunk {
                id: stalled.id.clone(),
                data: String::new()
            }
        ));
    }
    assert!(matches!(commands.try_recv(),Ok(Command::Cancel{id}) if id==stalled.id));
    assert!(dispatch(
        pc,
        Event::Done {
            id: other.id.clone()
        }
    ));
    assert!(matches!(other.events.try_recv(),Ok(Event::Done{id}) if id==other.id));
    drop(peers);
}
