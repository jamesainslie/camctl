//! Where the app is in its life: running, switching the preview to a fresh
//! camera, or quitting. Quitting wins over everything, so a switch that
//! finishes after quit began cannot open a camera again.

/// The app's phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    /// Nothing under way.
    #[default]
    Running,
    /// A camera switch is waiting for the old camera to stop.
    Switching,
    /// Quit is under way: nothing may open a camera.
    Quitting,
}

impl Phase {
    /// Start replacing the preview. False while quitting, when no camera
    /// may open.
    pub fn begin_switch(&mut self) -> bool {
        if *self == Self::Quitting {
            return false;
        }
        *self = Self::Switching;
        true
    }

    /// The replacement is in place, unless quit began meanwhile.
    pub fn end_switch(&mut self) {
        if *self == Self::Switching {
            *self = Self::Running;
        }
    }

    /// Quit began; this is final.
    pub fn quit(&mut self) {
        *self = Self::Quitting;
    }

    /// A camera switch is under way.
    pub fn is_switching(self) -> bool {
        self == Self::Switching
    }

    /// Quit is under way.
    pub fn is_quitting(self) -> bool {
        self == Self::Quitting
    }
}

#[cfg(test)]
mod tests {
    use super::Phase;

    #[test]
    fn a_switch_runs_and_ends() {
        let mut phase = Phase::default();
        assert!(phase.begin_switch());
        assert!(phase.is_switching());
        phase.end_switch();
        assert_eq!(phase, Phase::Running);
    }

    #[test]
    fn quitting_mid_switch_stays_quitting_when_the_switch_ends() {
        let mut phase = Phase::default();
        assert!(phase.begin_switch());
        phase.quit();
        phase.end_switch();
        assert!(phase.is_quitting());
        assert!(!phase.is_switching());
    }

    #[test]
    fn no_switch_starts_once_quitting() {
        let mut phase = Phase::default();
        phase.quit();
        assert!(!phase.begin_switch());
        assert!(phase.is_quitting());
    }
}
