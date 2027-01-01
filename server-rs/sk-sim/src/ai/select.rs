//! Package selection: which package an actor runs, and when the choice is re-made (docs/re/AI.md section 4).
//!
//! SkyrimVR.exe 1.4.15:
//! - `Character::sub_1405CD930` 0x1405D5F30 (SE 36193): the order (alias package, PKID list, DPLT list, running).
//! - `TESPackage::IsValid` 0x14044A990 (SE 28817): once-per-day and linked-ref gates, PSDT schedule, conditions.
//! - 0x14044B750 (SE 28827): the hour window; 0x140452D20 (SE 29028): the window's start hour;
//!   0x14044A4F0 (SE 28813): the day-of-week codes.
//! - 0x14064C170 (SE 38156) / 0x1406702D0 (SE 38614): the re-evaluation cadence by process level.
//!
//! Conditions (CTDA) are the condition engine's job: callers pass the result in. Everything else here is the engine's
//! own arithmetic, in the engine's float order.

/// The calendar as the package code reads it (`Calendar` at DAT_141F85108).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Calendar {
    /// GameMonth, 0..=11 (SE 35404 casts the global's float to int).
    pub month: i32,
    /// GameDay, 1..=31 (SE 35405).
    pub day: i32,
    /// Day of week, 0 (Sundas) ..= 6 (SE 35411).
    pub day_of_week: i32,
    /// GameHour, 0 <= h < 24 (SE 35406).
    pub hour: f32,
}

/// PSDT as the engine stores it (TESPackage +0x50..+0x58).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Schedule {
    /// -1 any.
    pub month: i8,
    /// -1 any; 0..=6 a day; 7 weekdays; 8 weekends; 9 Mon/Wed/Fri; 10 Tue/Thu.
    pub day_of_week: i8,
    /// 0 any.
    pub date: u8,
    /// -1 = no time window.
    pub hour: i8,
    pub minute: i8,
    /// Window length in minutes.
    pub duration_minutes: i32,
}

impl Schedule {
    pub const ALWAYS: Schedule = Schedule { month: -1, day_of_week: -1, date: 0, hour: -1, minute: -1, duration_minutes: 0 };

    /// 0x140452D20: `minute * 0.016666668 + hour` (minute is signed: -1 gives hour - 1/60, as coded).
    pub fn start_hour(&self) -> f32 {
        self.minute as i32 as f32 * 0.016_666_668 + self.hour as i32 as f32
    }
}

/// 0x14044B750: is `now` inside the window that starts at `start` and lasts `minutes`?
/// `[start, end)` when it ends before midnight; `now > start || now < end - 24` when it wraps; `now == start` always.
pub fn in_window(start: f32, minutes: i32, now: f32) -> bool {
    let end = minutes as f32 * 0.016_666_668 + start;
    if now != start {
        if end < 24.0 {
            if now <= start {
                return false;
            }
        } else if now <= start && end - 24.0 <= now {
            return false;
        }
        if end <= now {
            return false;
        }
    }
    true
}

/// 0x14044A4F0: does the day-of-week code match today (`yesterday` = test the previous day, wrapping 0 -> 6)?
pub fn day_of_week_matches(code: i8, cal: &Calendar, yesterday: bool) -> bool {
    let mut d = cal.day_of_week;
    if yesterday {
        d -= 1;
        if d < 0 {
            d = 6;
        }
    }
    match code {
        0..=6 => d == code as i32,
        7 => !(d == 0 || d == 6),
        8 => d == 0 || d == 6,
        9 => matches!(d, 1 | 3 | 5),
        10 => matches!(d, 2 | 4),
        _ => false,
    }
}

/// The schedule part of `TESPackage::IsValid` (0x14044A990): month, date, day of week, then the hour window.
/// When the window crosses midnight, "yesterday" also counts: the engine computes it as month - 1 (wrapping to 12, as
/// coded: months are 0..=11), date - 1 (wrapping to 30), and the previous weekday.
pub fn schedule_valid(s: &Schedule, cal: &Calendar) -> bool {
    let crosses = 24.0 < s.start_hour() + s.duration_minutes as f32 * 0.016_666_668;
    let (mut y_dow, mut y_date, mut y_month) = (false, false, false);
    if crosses {
        y_dow = day_of_week_matches(s.day_of_week, cal, true);
        let mut d = cal.day - 1;
        if d < 0 {
            d = 30;
        }
        y_date = s.date as i32 == d;
        let mut m = cal.month - 1;
        if m < 0 {
            m = 12;
        }
        y_month = s.month as i32 == m;
    }
    let month_ok = s.month == -1 || s.month as i32 == cal.month || y_month;
    let date_ok = s.date == 0 || s.date as i32 == cal.day || y_date;
    let dow_ok = s.day_of_week == -1 || day_of_week_matches(s.day_of_week, cal, false) || y_dow;
    if !(month_ok && date_ok && dow_ok) {
        return false;
    }
    if s.hour != -1 && !in_window(s.start_hour(), s.duration_minutes, cal.hour) {
        return false;
    }
    true
}

/// PKDT general flags read by IsValid.
pub mod flags {
    pub const ONCE_PER_DAY: u32 = 0x400;
    pub const MUST_COMPLETE: u32 = 0x8000;
    /// Checked by the selection: a chosen package with this flag is not replaced by the alias override.
    pub const NO_ALIAS_OVERRIDE: u32 = 0x10_0000;
}

/// What IsValid needs besides the schedule.
#[derive(Clone, Copy, Debug)]
pub struct ValidityInputs {
    /// PKDT flags (TESPackage +0x20).
    pub flags: u32,
    /// The package is of type 6, 12 or 13 with a "near linked reference" location (or type 12 with its +0x2A bit 6),
    /// and the actor has no such linked reference.
    pub missing_linked_ref: bool,
    /// The actor already ran it since the last reset (ExtraRunOncePacks).
    pub ran_today: bool,
    /// The package's CTDA conditions (and, for types 0x12/0x13, the template's) passed for the actor.
    pub conditions_pass: bool,
}

/// `TESPackage::IsValid` 0x14044A990.
pub fn is_valid(s: &Schedule, v: &ValidityInputs, cal: &Calendar) -> bool {
    let needs_once = v.missing_linked_ref || v.flags & flags::MUST_COMPLETE != 0 || v.flags & flags::ONCE_PER_DAY != 0;
    if needs_once {
        if v.flags & flags::ONCE_PER_DAY == 0 || v.ran_today {
            return false;
        }
    }
    schedule_valid(s, cal) && v.conditions_pass
}

/// `Character::sub_1405CD930` 0x1405D5F30: the package an actor should run.
/// 1. a package a quest alias forces on the actor; 2. the NPC's PKID list in record order, first valid wins;
/// 3. the NPC's DPLT form list, first valid wins; 4. the package already running.
/// (The engine then lets an alias override replace a package that lacks flags::NO_ALIAS_OVERRIDE, TESNPC::sub_14035EE70,
/// SE 24169: not decoded, so not here.)
pub fn select(alias: Option<u32>, pkid: &[u32], dplt: &[u32], running: Option<u32>, mut valid: impl FnMut(u32) -> bool) -> Option<u32> {
    if alias.is_some() {
        return alias;
    }
    pkid.iter().copied().find(|&p| valid(p)).or_else(|| dplt.iter().copied().find(|&p| valid(p))).or(running)
}

/// The actor's process level as the re-evaluation sees it (0x14064C170).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Process {
    /// high and middle-high (the process has middle-high data): 0x1406702D0.
    Near,
    /// middle-low only: every AI update re-runs the selection (0x1406919A0, not decoded further).
    MiddleLow,
    /// low: only when the integer hour changes, no package is running, or forced.
    Low,
}

/// The per-actor re-evaluation clock (process +0x48 last integer hour; middle-high +0x2A4 the timer).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EvalClock {
    pub last_hour: i32,
    pub timer: f32,
}

impl Default for EvalClock {
    fn default() -> Self {
        EvalClock { last_hour: -1, timer: 0.0 }
    }
}

/// The gates of 0x1406702D0 for the near process levels.
#[derive(Clone, Copy, Debug)]
pub struct EvalGates {
    /// (actor +0xC0 >> 14) & 0xF; re-evaluation only in states 0 (none), 3 (sitting), 7 (sleeping).
    pub sit_state: u8,
    /// A run-once (interrupt) package is running (ActorProcess SE 38818 non-null).
    pub run_once_package: bool,
    /// SE 38912 (not decoded) answered true.
    pub blocked: bool,
}

impl EvalClock {
    /// Should the selection run on this AI update? `dt` = real seconds since the last call (the engine subtracts the
    /// frame time, DAT_1430C3A08, from the timer every call). `forced` = EvaluatePackage, cell load, end of dialogue, ...
    pub fn should_evaluate(&mut self, process: Process, gates: &EvalGates, has_package: bool, forced: bool, hour: f32, dt: f32, timer_reset: f32) -> bool {
        match process {
            Process::MiddleLow => true,
            Process::Low => {
                if !forced && has_package && self.last_hour == hour as i32 {
                    return false;
                }
                self.last_hour = hour as i32;
                true
            }
            Process::Near => {
                if !matches!(gates.sit_state, 0 | 3 | 7) || (gates.run_once_package && !forced) || gates.blocked {
                    return false;
                }
                let mut run = false;
                if forced || !has_package || self.timer <= 0.0 || self.last_hour != hour as i32 {
                    run = true;
                    self.last_hour = hour as i32;
                    self.timer = timer_reset;
                }
                self.timer -= dt;
                run
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cal(hour: f32) -> Calendar {
        Calendar { month: 7, day: 17, day_of_week: 3, hour }
    }
    fn sched(hour: i8, minutes: i32) -> Schedule {
        Schedule { month: -1, day_of_week: -1, date: 0, hour, minute: 0, duration_minutes: minutes }
    }

    #[test]
    fn window_is_start_inclusive_end_exclusive() {
        // DelphineInnServices6x18: 06:00 for 1080 min
        assert!(!in_window(6.0, 1080, 5.99));
        assert!(in_window(6.0, 1080, 6.0));
        assert!(in_window(6.0, 1080, 23.99));
        // end = 1080 * 0.016666668 + 6 rounds to exactly 24.0 in f32, so the wrap branch is taken: midnight is outside
        assert!(!in_window(6.0, 1080, 0.0));
        // DelphineSleep0x6: 00:00 for 360
        assert!(in_window(0.0, 360, 0.0));
        assert!(in_window(0.0, 360, 5.99));
        // 360 * 0.016666668 rounds to 6.0000005 in f32: the window still holds at exactly 6.0 (the engine's arithmetic)
        assert!(in_window(0.0, 360, 6.0));
        assert!(!in_window(0.0, 360, 6.001));
    }

    #[test]
    fn window_wraps_midnight() {
        // 22:00 for 240 min = 22..02
        assert!(in_window(22.0, 240, 23.0));
        assert!(in_window(22.0, 240, 1.5));
        assert!(!in_window(22.0, 240, 2.0));
        assert!(!in_window(22.0, 240, 21.0));
    }

    #[test]
    fn delphines_day_from_her_list() {
        // entries 10-14 of her PKID list (AI.md 4.5), with entries 1-9 invalid
        let list = [(0x996E2u32, sched(18, 60)), (0x996E3, sched(6, 60)), (0x2C746, sched(6, 1080)), (0x2C812, sched(0, 360)), (0x9F3F1, Schedule::ALWAYS)];
        let ids: Vec<u32> = list.iter().map(|x| x.0).collect();
        let at = |h: f32| {
            select(None, &ids, &[], None, |p| {
                let s = list.iter().find(|x| x.0 == p).unwrap().1;
                is_valid(&s, &ValidityInputs { flags: 0x20_0000, missing_linked_ref: false, ran_today: false, conditions_pass: true }, &cal(h))
            })
        };
        assert_eq!(at(0.0), Some(0x2C812));
        assert_eq!(at(5.5), Some(0x2C812));
        assert_eq!(at(6.0), Some(0x996E3));
        assert_eq!(at(6.99), Some(0x996E3));
        assert_eq!(at(7.0), Some(0x2C746));
        assert_eq!(at(18.0), Some(0x996E2));
        assert_eq!(at(19.0), Some(0x2C746));
        assert_eq!(at(23.9), Some(0x2C746));
    }

    #[test]
    fn once_flags() {
        let s = Schedule::ALWAYS;
        let c = cal(12.0);
        let v = |flags, missing, ran| ValidityInputs { flags, missing_linked_ref: missing, ran_today: ran, conditions_pass: true };
        assert!(is_valid(&s, &v(0, false, false), &c));
        assert!(!is_valid(&s, &v(flags::MUST_COMPLETE, false, false), &c), "0x8000 alone is invalid");
        assert!(is_valid(&s, &v(flags::ONCE_PER_DAY, false, false), &c));
        assert!(!is_valid(&s, &v(flags::ONCE_PER_DAY, false, true), &c));
        assert!(!is_valid(&s, &v(0, true, false), &c), "missing linked ref without once-per-day");
        assert!(!is_valid(&s, &ValidityInputs { conditions_pass: false, ..v(0, false, false) }, &c));
    }

    #[test]
    fn day_of_week_codes() {
        let c = |d| Calendar { month: 0, day: 1, day_of_week: d, hour: 12.0 };
        assert!(day_of_week_matches(7, &c(1), false) && !day_of_week_matches(7, &c(0), false) && !day_of_week_matches(7, &c(6), false));
        assert!(day_of_week_matches(8, &c(0), false) && day_of_week_matches(8, &c(6), false) && !day_of_week_matches(8, &c(3), false));
        assert!(day_of_week_matches(9, &c(5), false) && !day_of_week_matches(9, &c(2), false));
        assert!(day_of_week_matches(10, &c(4), false) && !day_of_week_matches(10, &c(5), false));
        assert!(day_of_week_matches(6, &c(0), true), "yesterday of Sundas is 6");
    }

    #[test]
    fn selection_order() {
        assert_eq!(select(Some(9), &[1, 2], &[3], Some(4), |_| true), Some(9));
        assert_eq!(select(None, &[1, 2], &[3], Some(4), |p| p == 2), Some(2));
        assert_eq!(select(None, &[1, 2], &[3], Some(4), |p| p == 3), Some(3));
        assert_eq!(select(None, &[1, 2], &[3], Some(4), |_| false), Some(4));
    }

    #[test]
    fn near_cadence_is_15s_and_the_hour() {
        let g = EvalGates { sit_state: 0, run_once_package: false, blocked: false };
        let mut c = EvalClock::default();
        let dt = 1.0 / 54.0;
        assert!(c.should_evaluate(Process::Near, &g, true, false, 10.0, dt, 15.0));
        let mut n = 0;
        let mut t = 0.0f32;
        // 20 real seconds within the same game hour: the timer fires once more (at 15 s)
        for _ in 0..(20 * 54) {
            t += dt;
            if c.should_evaluate(Process::Near, &g, true, false, 10.0 + t / 180.0, dt, 15.0) {
                n += 1;
            }
        }
        assert_eq!(n, 1);
        // the integer hour changes: at once
        assert!(c.should_evaluate(Process::Near, &g, true, false, 11.0, dt, 15.0));
        // mid sit-transition: never
        let busy = EvalGates { sit_state: 5, ..g };
        assert!(!c.should_evaluate(Process::Near, &busy, true, true, 12.0, dt, 15.0));
        // low process: only on the hour
        let mut l = EvalClock::default();
        assert!(l.should_evaluate(Process::Low, &g, true, false, 3.2, dt, 15.0));
        assert!(!l.should_evaluate(Process::Low, &g, true, false, 3.9, dt, 15.0));
        assert!(l.should_evaluate(Process::Low, &g, true, false, 4.0, dt, 15.0));
    }
}
