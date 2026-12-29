//! An analytical solution for a damped scalar spring with a constant target.

/// Physics parameters in seconds and the units of the animated value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringConfig {
    /// Restoring force per unit of displacement.
    pub stiffness: f32,
    /// Resistive force per unit of velocity. Zero means no damping.
    pub damping: f32,
    /// Inertia of the animated value.
    pub mass: f32,
    /// Maximum distance from the target at rest.
    pub position_epsilon: f32,
    /// Maximum absolute velocity at rest, in units per second.
    pub velocity_epsilon: f32,
}

impl Default for SpringConfig {
    fn default() -> Self {
        Self {
            stiffness: 170.,
            damping: 26.,
            mass: 1.,
            position_epsilon: 0.001,
            velocity_epsilon: 0.001,
        }
    }
}

impl SpringConfig {
    fn sanitized(self) -> Self {
        fn positive(value: f32, fallback: f32) -> f32 {
            if value.is_finite() && value > 0. {
                value
            } else {
                fallback
            }
        }
        let defaults = Self::default();
        Self {
            stiffness: positive(self.stiffness, defaults.stiffness),
            damping: if self.damping == 0. {
                0.
            } else {
                positive(self.damping, defaults.damping)
            },
            mass: positive(self.mass, defaults.mass),
            position_epsilon: positive(self.position_epsilon, defaults.position_epsilon),
            velocity_epsilon: positive(self.velocity_epsilon, defaults.velocity_epsilon),
        }
    }
}

/// The position and velocity of a spring at the current time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringState {
    /// The value in the caller's units.
    pub position: f32,
    /// The change in value per second.
    pub velocity: f32,
}

/// A scalar spring that preserves velocity when retargeted.
#[derive(Clone, Debug)]
pub struct Spring {
    config: SpringConfig,
    state: SpringState,
    target: f32,
}

impl Spring {
    /// Creates a spring at rest. Invalid parameters use their defaults.
    pub fn new(position: f32, config: SpringConfig) -> Self {
        let position = if position.is_finite() { position } else { 0. };
        Self {
            config: config.sanitized(),
            state: SpringState {
                position,
                velocity: 0.,
            },
            target: position,
        }
    }

    /// Reads the current position and velocity.
    pub fn state(&self) -> SpringState {
        self.state
    }

    /// Changes the destination. A non-finite destination is ignored.
    pub fn set_target(&mut self, target: f32) {
        if target.is_finite() {
            self.target = target;
        }
    }

    /// Gives the spring an initial velocity in units per second.
    pub fn set_velocity(&mut self, velocity: f32) {
        if velocity.is_finite() {
            self.state.velocity = velocity;
        }
    }

    /// Immediately sets the value to its target and stops motion.
    pub fn snap(&mut self) -> SpringState {
        self.state = SpringState {
            position: self.target,
            velocity: 0.,
        };
        self.state
    }

    /// Reports whether both distance and velocity are within the rest thresholds.
    pub fn is_settled(&self) -> bool {
        (self.state.position - self.target).abs() <= self.config.position_epsilon
            && self.state.velocity.abs() <= self.config.velocity_epsilon
    }

    /// Advances by seconds. Invalid and non-positive deltas have no effect.
    /// After a pause longer than one second, the spring resumes at its target.
    pub fn step(&mut self, dt: f32) -> SpringState {
        if !dt.is_finite() || dt <= 0. {
            return self.state;
        }
        if dt > 1. || self.is_settled() {
            return self.snap();
        }

        let t = f64::from(dt);
        let target = f64::from(self.target);
        let x = f64::from(self.state.position) - target;
        let v = f64::from(self.state.velocity);
        let mass = f64::from(self.config.mass);
        let frequency_squared = f64::from(self.config.stiffness) / mass;
        let decay = f64::from(self.config.damping) / (2. * mass);
        let discriminant = decay * decay - frequency_squared;

        let (x, v) = if discriminant.abs() <= frequency_squared * 1e-12 {
            let envelope = (-decay * t).exp();
            let slope = v + decay * x;
            let position = x + slope * t;
            (envelope * position, envelope * (slope - decay * position))
        } else if discriminant < 0. {
            let frequency = (-discriminant).sqrt();
            let (sin, cos) = (frequency * t).sin_cos();
            let envelope = (-decay * t).exp();
            let sine = (v + decay * x) / frequency;
            let position = x * cos + sine * sin;
            let slope = frequency * (sine * cos - x * sin);
            (envelope * position, envelope * (slope - decay * position))
        } else {
            let split = discriminant.sqrt();
            let fast = -decay - split;
            // The product of the roots avoids cancellation at high damping.
            let slow = frequency_squared / fast;
            let a = (v - fast * x) / (slow - fast);
            let b = x - a;
            let slow_part = a * (slow * t).exp();
            let fast_part = b * (fast * t).exp();
            (slow_part + fast_part, slow * slow_part + fast * fast_part)
        };

        self.state = SpringState {
            position: (target + x) as f32,
            velocity: v as f32,
        };
        if !self.state.position.is_finite() || !self.state.velocity.is_finite() || self.is_settled()
        {
            return self.snap();
        }
        self.state
    }

    /// Advances the spring or instantly settles when reduced motion is enabled.
    pub fn step_with_reduce_motion(&mut self, dt: f32, reduce_motion: bool) -> SpringState {
        if reduce_motion {
            self.snap()
        } else {
            self.step(dt)
        }
    }
}
