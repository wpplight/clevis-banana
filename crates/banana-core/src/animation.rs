use agent_contracts::Point;

/// Cubic ease-in-out, clamped to the unit interval.
pub fn ease_in_out_cubic(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// A deterministic, time-based flight tween.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlightAnimation {
    pub from: Point,
    pub to: Point,
    pub duration_secs: f64,
    pub elapsed_secs: f64,
}

impl FlightAnimation {
    pub fn new(from: Point, to: Point, duration_secs: f64) -> Self {
        Self {
            from,
            to,
            duration_secs: duration_secs.max(0.0),
            elapsed_secs: 0.0,
        }
    }

    pub fn progress(&self) -> f64 {
        if self.duration_secs <= 0.0 {
            1.0
        } else {
            (self.elapsed_secs / self.duration_secs).clamp(0.0, 1.0)
        }
    }

    pub fn eased_progress(&self) -> f64 {
        ease_in_out_cubic(self.progress())
    }

    pub fn position(&self) -> Point {
        self.from.lerp(self.to, self.eased_progress())
    }

    pub fn advance(&mut self, delta_secs: f64) -> bool {
        self.elapsed_secs = (self.elapsed_secs + delta_secs.max(0.0)).min(self.duration_secs);
        self.progress() >= 1.0
    }

    pub fn is_complete(&self) -> bool {
        self.progress() >= 1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easing_has_fixed_endpoints_and_midpoint() {
        assert_eq!(ease_in_out_cubic(-1.0), 0.0);
        assert_eq!(ease_in_out_cubic(0.0), 0.0);
        assert_eq!(ease_in_out_cubic(0.5), 0.5);
        assert_eq!(ease_in_out_cubic(1.0), 1.0);
        assert_eq!(ease_in_out_cubic(2.0), 1.0);
    }

    #[test]
    fn flight_interpolates_and_clamps_time() {
        let mut flight = FlightAnimation::new(Point::new(0.0, 0.0), Point::new(100.0, 50.0), 2.0);
        assert_eq!(flight.position(), Point::new(0.0, 0.0));
        assert!(!flight.advance(1.0));
        assert_eq!(flight.position(), Point::new(50.0, 25.0));
        assert!(flight.advance(5.0));
        assert_eq!(flight.position(), Point::new(100.0, 50.0));
        assert_eq!(flight.elapsed_secs, 2.0);
    }

    #[test]
    fn zero_duration_flight_completes_immediately() {
        let flight = FlightAnimation::new(Point::new(1.0, 2.0), Point::new(3.0, 4.0), 0.0);
        assert!(flight.is_complete());
        assert_eq!(flight.position(), Point::new(3.0, 4.0));
    }
}
