//! Wait: `BGSProcedureWait` (docs/re/AI.md 17.1), SkyrimVR.exe 1.4.15. Func12 0x140441E60 (SE 28661).

/// The exec state's +0x08: the seconds left (negative until the first update).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WaitState {
    pub left: f32,
}

impl Default for WaitState {
    fn default() -> Self {
        WaitState { left: -1.0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitStep {
    Running,
    /// "Stop Movement Flag" (parameter 1) with the actor moving: `Actor::StopMoving(1.0)`, and keep counting
    StopMoving,
    Done,
}

/// One update. `wait_time` = parameter 0 (seconds; 10 without it), `stop_movement` = parameter 1, `moving` =
/// `Actor::IsMoving`, `dt` = the update's seconds (the package context's +0x30 on foot; mounted, the process' own,
/// SE 38157). A wait time of exactly 0 never ends (the count only runs while it is above 0).
pub fn update(st: &mut WaitState, wait_time: Option<f32>, stop_movement: bool, moving: bool, dt: f32) -> WaitStep {
    if st.left < 0.0 {
        st.left = wait_time.unwrap_or(10.0);
    }
    let stop = stop_movement && moving;
    if 0.0 < st.left {
        st.left -= dt;
        if st.left <= 0.0 {
            return WaitStep::Done;
        }
    }
    if stop {
        WaitStep::StopMoving
    } else {
        WaitStep::Running
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_down_the_parameter_or_ten() {
        let mut s = WaitState::default();
        assert_eq!(update(&mut s, Some(1.0), false, false, 0.4), WaitStep::Running);
        assert_eq!(update(&mut s, Some(1.0), true, true, 0.4), WaitStep::StopMoving);
        assert_eq!(update(&mut s, Some(1.0), false, false, 0.4), WaitStep::Done);
        let mut s = WaitState::default();
        update(&mut s, None, false, false, 0.0);
        assert_eq!(s.left, 10.0);
        let mut s = WaitState::default();
        for _ in 0..100 {
            assert_eq!(update(&mut s, Some(0.0), false, false, 1.0), WaitStep::Running, "a zero wait never ends");
        }
    }
}
