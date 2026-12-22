use agent_contracts::Point;
use banana_core::{BananaMachine, BananaState};

#[test]
fn bridge_style_event_stream_drives_banana_position() {
    let mut machine = BananaMachine::default();
    machine.think("inspect page").unwrap();
    machine
        .fly_to(Point::new(600.0, 178.0), 0.65, "demo fly")
        .unwrap();
    assert!(matches!(machine.state(), BananaState::Flying { .. }));
    for _ in 0..20 {
        machine.tick(0.033);
    }
    assert_eq!(machine.position(), Point::new(600.0, 178.0));
    assert!(matches!(machine.state(), BananaState::Acting { .. }));
    machine.finish_action().unwrap();
    assert_eq!(machine.state(), &BananaState::Idle);
}

#[test]
fn idle_event_resets_a_flight() {
    let mut machine = BananaMachine::default();
    machine.fly_to(Point::new(10.0, 10.0), 1.0, "fly").unwrap();
    machine.cancel();
    assert_eq!(machine.state(), &BananaState::Idle);
    assert_eq!(machine.position(), Point::new(80.0, 80.0));
}
