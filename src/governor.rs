//! The performance governor.
//!
//! This is the heart of RustPaper and the reason it exists. Wallpaper Engine
//! and Lively both have a tendency to keep rendering at full tilt even when
//! nothing of the wallpaper is visible, which is how a 3080 Ti ends up pinned.
//!
//! The governor's job is to look at the current machine state once per tick and
//! decide what the render loop should do: run at some FPS, or stop entirely. The
//! decision logic here is deliberately pure (it takes a [`SystemState`] and
//! returns a [`RenderDecision`]) so it can be unit tested without touching
//! Win32. The platform layer is responsible for filling in a `SystemState`.

/// How the machine is powered right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSource {
    Ac,
    Battery,
    Unknown,
}

/// A snapshot of everything the governor needs to make a decision.
#[derive(Debug, Clone, Copy)]
pub struct SystemState {
    /// A real fullscreen app (game, video, presentation) owns the screen.
    pub fullscreen_app_active: bool,
    /// The wallpaper's monitor is fully covered by an opaque foreground window
    /// (e.g. a maximized browser). Nothing of the wallpaper is visible.
    pub wallpaper_occluded: bool,
    /// The user's session is locked or the monitor is asleep.
    pub session_idle: bool,
    pub power: PowerSource,
}

/// User-tunable limits the governor applies on top of the live system state.
#[derive(Debug, Clone, Copy)]
pub struct GovernorPolicy {
    /// Hard FPS ceiling the wallpaper is never allowed to exceed.
    pub max_fps: u32,
    /// FPS ceiling while on battery. Set equal to `max_fps` to not throttle.
    pub battery_fps: u32,
    /// Pause completely when a fullscreen app is focused. Almost always wanted.
    pub pause_on_fullscreen: bool,
    /// Pause when the wallpaper is fully hidden behind another window.
    pub pause_when_occluded: bool,
    /// Pause entirely while on battery instead of just throttling.
    pub pause_on_battery: bool,
}

impl Default for GovernorPolicy {
    fn default() -> Self {
        Self {
            max_fps: 60,
            battery_fps: 24,
            pause_on_fullscreen: true,
            pause_when_occluded: true,
            pause_on_battery: false,
        }
    }
}

/// What the render loop should do this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderDecision {
    /// Render at this many frames per second (always >= 1).
    Render { fps: u32 },
    /// Do not render. The reason is kept for logging / the tray tooltip.
    Pause { reason: PauseReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    FullscreenApp,
    Occluded,
    SessionIdle,
    Battery,
    UserRequested,
}

impl PauseReason {
    pub fn as_str(self) -> &'static str {
        match self {
            PauseReason::FullscreenApp => "fullscreen app active",
            PauseReason::Occluded => "wallpaper hidden",
            PauseReason::SessionIdle => "session locked / display off",
            PauseReason::Battery => "on battery",
            PauseReason::UserRequested => "paused by user",
        }
    }
}

/// Decide what to do given the live state and the user's policy.
///
/// Pause conditions win over FPS selection, and are checked in order of how
/// much they save: a locked session and a fullscreen game save the most.
pub fn decide(state: SystemState, policy: GovernorPolicy, user_paused: bool) -> RenderDecision {
    use PauseReason::*;

    if user_paused {
        return RenderDecision::Pause { reason: UserRequested };
    }
    if state.session_idle {
        return RenderDecision::Pause { reason: SessionIdle };
    }
    if policy.pause_on_fullscreen && state.fullscreen_app_active {
        return RenderDecision::Pause { reason: FullscreenApp };
    }
    if policy.pause_when_occluded && state.wallpaper_occluded {
        return RenderDecision::Pause { reason: Occluded };
    }
    if policy.pause_on_battery && state.power == PowerSource::Battery {
        return RenderDecision::Pause { reason: Battery };
    }

    let fps = match state.power {
        PowerSource::Battery => policy.battery_fps.min(policy.max_fps),
        _ => policy.max_fps,
    };
    RenderDecision::Render { fps: fps.max(1) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active() -> SystemState {
        SystemState {
            fullscreen_app_active: false,
            wallpaper_occluded: false,
            session_idle: false,
            power: PowerSource::Ac,
        }
    }

    #[test]
    fn renders_at_max_fps_when_visible_on_ac() {
        let d = decide(active(), GovernorPolicy::default(), false);
        assert_eq!(d, RenderDecision::Render { fps: 60 });
    }

    #[test]
    fn fullscreen_app_pauses() {
        let mut s = active();
        s.fullscreen_app_active = true;
        assert_eq!(
            decide(s, GovernorPolicy::default(), false),
            RenderDecision::Pause { reason: PauseReason::FullscreenApp }
        );
    }

    #[test]
    fn occlusion_pauses_the_wallpaper() {
        let mut s = active();
        s.wallpaper_occluded = true;
        assert_eq!(
            decide(s, GovernorPolicy::default(), false),
            RenderDecision::Pause { reason: PauseReason::Occluded }
        );
    }

    #[test]
    fn battery_throttles_but_does_not_pause_by_default() {
        let mut s = active();
        s.power = PowerSource::Battery;
        assert_eq!(
            decide(s, GovernorPolicy::default(), false),
            RenderDecision::Render { fps: 24 }
        );
    }

    #[test]
    fn battery_can_pause_when_policy_says_so() {
        let mut s = active();
        s.power = PowerSource::Battery;
        let policy = GovernorPolicy { pause_on_battery: true, ..GovernorPolicy::default() };
        assert_eq!(
            decide(s, policy, false),
            RenderDecision::Pause { reason: PauseReason::Battery }
        );
    }

    #[test]
    fn user_pause_beats_everything() {
        assert_eq!(
            decide(active(), GovernorPolicy::default(), true),
            RenderDecision::Pause { reason: PauseReason::UserRequested }
        );
    }

    #[test]
    fn fps_never_zero() {
        let policy = GovernorPolicy { max_fps: 0, battery_fps: 0, ..GovernorPolicy::default() };
        assert_eq!(decide(active(), policy, false), RenderDecision::Render { fps: 1 });
    }
}
