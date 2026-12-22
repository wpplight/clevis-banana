use crate::animation::FlightAnimation;
use agent_contracts::Point;

/// The externally visible Banana state.
#[derive(Clone, Debug, PartialEq)]
pub enum BananaState {
    Idle,
    Thinking,
    Flying { target: Point },
    Acting { action: String },
}

/// Mutable state machine used by both the plugin and the GPUI prototype.
#[derive(Clone, Debug)]
pub struct BananaMachine {
    position: Point,
    state: BananaState,
    animation: Option<FlightAnimation>,
    pending_action: Option<String>,
    thought: String,
}

impl Default for BananaMachine {
    fn default() -> Self {
        Self::new(Point::new(80.0, 80.0))
    }
}

impl BananaMachine {
    pub fn new(position: Point) -> Self {
        Self {
            position,
            state: BananaState::Idle,
            animation: None,
            pending_action: None,
            thought: String::new(),
        }
    }

    pub fn position(&self) -> Point {
        self.position
    }

    pub fn state(&self) -> &BananaState {
        &self.state
    }

    pub fn thought(&self) -> &str {
        &self.thought
    }

    pub fn animation_progress(&self) -> Option<f64> {
        self.animation.as_ref().map(FlightAnimation::progress)
    }

    pub fn think(&mut self, thought: impl Into<String>) -> Result<(), String> {
        if !matches!(self.state, BananaState::Idle) {
            return Err(format!("cannot think from state {:?}", self.state));
        }
        self.thought = thought.into();
        self.state = BananaState::Thinking;
        Ok(())
    }

    pub fn fly_to(
        &mut self,
        target: Point,
        duration_secs: f64,
        action: impl Into<String>,
    ) -> Result<(), String> {
        if matches!(self.state, BananaState::Flying { .. }) {
            return Err("Banana is already flying".into());
        }
        self.pending_action = Some(action.into());
        self.animation = Some(FlightAnimation::new(self.position, target, duration_secs));
        self.state = BananaState::Flying { target };
        Ok(())
    }

    pub fn act(&mut self, action: impl Into<String>) -> Result<(), String> {
        if !matches!(self.state, BananaState::Idle) {
            return Err(format!("cannot act from state {:?}", self.state));
        }
        self.state = BananaState::Acting {
            action: action.into(),
        };
        Ok(())
    }

    /// Advances a flight. Returns true when a frame changed.
    pub fn tick(&mut self, delta_secs: f64) -> bool {
        let Some(animation) = self.animation.as_mut() else {
            return false;
        };
        if animation.advance(delta_secs) {
            self.position = animation.to;
            self.animation = None;
            self.state = BananaState::Acting {
                action: self
                    .pending_action
                    .take()
                    .unwrap_or_else(|| "arrived".to_string()),
            };
        } else {
            self.position = animation.position();
        }
        true
    }

    pub fn finish_action(&mut self) -> Result<(), String> {
        if !matches!(self.state, BananaState::Acting { .. }) {
            return Err(format!("cannot finish action from state {:?}", self.state));
        }
        self.state = BananaState::Idle;
        Ok(())
    }

    pub fn cancel(&mut self) {
        self.animation = None;
        self.pending_action = None;
        self.state = BananaState::Idle;
        self.thought.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_agent_cycle_transitions_cleanly() {
        let mut machine = BananaMachine::new(Point::new(0.0, 0.0));
        machine.think("inspect the page").unwrap();
        assert_eq!(machine.state(), &BananaState::Thinking);
        machine
            .fly_to(Point::new(120.0, 80.0), 1.0, "click banana.button")
            .unwrap();
        assert_eq!(machine.position(), Point::new(0.0, 0.0));
        assert!(machine.tick(0.5));
        assert!(matches!(machine.state(), BananaState::Flying { .. }));
        assert!(machine.tick(0.5));
        assert_eq!(
            machine.state(),
            &BananaState::Acting {
                action: "click banana.button".into()
            }
        );
        machine.finish_action().unwrap();
        assert_eq!(machine.state(), &BananaState::Idle);
    }

    #[test]
    fn invalid_transitions_are_rejected() {
        let mut machine = BananaMachine::new(Point::new(0.0, 0.0));
        assert!(machine.finish_action().is_err());
        machine.think("one").unwrap();
        assert!(machine.think("two").is_err());
        machine.cancel();
        assert_eq!(machine.state(), &BananaState::Idle);
    }

    #[test]
    fn cancel_during_flight_stops_at_current_position() {
        let mut machine = BananaMachine::new(Point::new(0.0, 0.0));
        machine
            .fly_to(Point::new(100.0, 0.0), 1.0, "arrive")
            .unwrap();
        machine.tick(0.25);
        let stopped_at = machine.position();
        machine.cancel();
        assert_eq!(machine.position(), stopped_at);
        assert_eq!(machine.state(), &BananaState::Idle);
        assert!(machine.animation_progress().is_none());
    }
}
