//! Personal loot: the per-character container take record (docs/design/loot.md).
//!
//! Every player has their own copy of every container. What the server keeps is what each *character* (pid) took from each
//! container, net per form, and the count their copy held when the first visit opened, so a returning game (an old save, a
//! relaunch, another PC) can be told how many of each form it may still hold: `max`.
//!
//! A visit's result is a detail string: delta words `<form8hex>:<signed n>[q]` (`q`: a quest item; ignored here), then, after
//! the word `base`, base words `<form8hex>:<n>` (the count the copy held when the visit opened). Recorded once per
//! (pid, key, seq); the first base written for a form wins, so a second visit's base (already reduced by the first take) never
//! overwrites the original.

use std::collections::{BTreeMap, BTreeSet};

/// Forms kept per (pid, container).
const MAX_FORMS: usize = 256;
/// (pid, container) records kept.
const MAX_RECORDS: usize = 50_000;
/// Visits remembered for the exactly-once check.
const MAX_SEEN: usize = 200_000;
/// A count beyond this is not a count.
const MAX_COUNT: i64 = 1_000_000_000;

#[derive(Default)]
pub struct Loot {
    rec: BTreeMap<(String, String), BTreeMap<u32, (i64, Option<i64>)>>, // (pid, key) -> form -> (net, base)
    seen: BTreeSet<(String, String, u64)>,
}

fn form_of(s: &str) -> Option<u32> {
    (s.len() == 8 && s.bytes().all(|c| c.is_ascii_hexdigit())).then(|| u32::from_str_radix(s, 16).ok()).flatten()
}

fn count_of(s: &str) -> Option<i64> {
    (s.len() <= 12).then(|| s.parse::<i64>().ok()).flatten().filter(|n| n.abs() <= MAX_COUNT)
}

impl Loot {
    /// Has this visit been recorded?
    pub fn seen(&self, pid: &str, key: &str, seq: u64) -> bool {
        self.seen.contains(&(pid.to_string(), key.to_string(), seq))
    }

    /// Records a visit. False if (pid, key, seq) was recorded before (or the tables are full): nothing changes.
    pub fn apply(&mut self, pid: &str, key: &str, seq: u64, detail: &str) -> bool {
        let id = (pid.to_string(), key.to_string(), seq);
        if self.seen.contains(&id) || self.seen.len() >= MAX_SEEN {
            return false;
        }
        let rk = (pid.to_string(), key.to_string());
        if !self.rec.contains_key(&rk) && self.rec.len() >= MAX_RECORDS {
            return false;
        }
        self.seen.insert(id);
        let forms = self.rec.entry(rk).or_default();
        let mut in_base = false;
        for w in detail.split_whitespace() {
            if w == "base" {
                in_base = true;
                continue;
            }
            let Some((f, n)) = w.split_once(':') else { continue };
            let Some(form) = form_of(f) else { continue };
            let n = n.strip_suffix('q').unwrap_or(n);
            let Some(n) = count_of(n) else { continue };
            if !forms.contains_key(&form) && forms.len() >= MAX_FORMS {
                continue;
            }
            let e = forms.entry(form).or_insert((0, None));
            if in_base {
                if n >= 0 && e.1.is_none() {
                    e.1 = Some(n);
                }
            } else {
                e.0 = (e.0 + n).clamp(-MAX_COUNT, MAX_COUNT);
            }
        }
        true
    }

    /// `<form>:<count>` words (sorted by form) for every form this character has taken from, with the most its copy may hold now.
    pub fn max_words(&self, pid: &str, key: &str) -> String {
        let Some(forms) = self.rec.get(&(pid.to_string(), key.to_string())) else { return String::new() };
        forms
            .iter()
            .filter_map(|(f, &(net, base))| (net < 0).then_some(base).flatten().map(|b| format!("{f:08X}:{}", (b + net).max(0))))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const P: &str = "aaaaaaaa11111111";

    #[test]
    fn a_take_lowers_the_max_from_the_base() {
        let mut l = Loot::default();
        assert!(l.apply(P, "cont:1", 1, "0001348A:-3 base 0001348A:10"));
        assert_eq!(l.max_words(P, "cont:1"), "0001348A:7");
    }

    #[test]
    fn a_second_visit_keeps_the_first_base() {
        let mut l = Loot::default();
        l.apply(P, "cont:1", 1, "0001348A:-3 base 0001348A:10");
        assert!(l.apply(P, "cont:1", 2, "0001348A:-2 base 0001348A:7"));
        assert_eq!(l.max_words(P, "cont:1"), "0001348A:5");
    }

    #[test]
    fn a_put_raises_the_net() {
        let mut l = Loot::default();
        l.apply(P, "cont:1", 1, "0001348A:-3 base 0001348A:10");
        l.apply(P, "cont:1", 2, "0001348A:2");
        assert_eq!(l.max_words(P, "cont:1"), "0001348A:9");
        l.apply(P, "cont:1", 3, "0001348A:5");
        assert_eq!(l.max_words(P, "cont:1"), "", "net no longer negative: no limit");
    }

    #[test]
    fn a_repeated_visit_is_counted_once() {
        let mut l = Loot::default();
        assert!(l.apply(P, "cont:1", 1, "0001348A:-3 base 0001348A:10"));
        assert!(!l.apply(P, "cont:1", 1, "0001348A:-3 base 0001348A:10"));
        assert!(l.seen(P, "cont:1", 1));
        assert_eq!(l.max_words(P, "cont:1"), "0001348A:7");
    }

    #[test]
    fn the_quest_suffix_is_parsed_and_forms_without_a_base_give_nothing() {
        let mut l = Loot::default();
        l.apply(P, "cont:1", 1, "0002AAAA:-1q 0001348A:-2 base 0002AAAA:1");
        assert_eq!(l.max_words(P, "cont:1"), "0002AAAA:0");
    }

    #[test]
    fn the_max_is_never_negative_and_sorted() {
        let mut l = Loot::default();
        l.apply(P, "cont:1", 1, "000B0000:-9 0001348A:-1 base 000B0000:4 0001348A:3");
        assert_eq!(l.max_words(P, "cont:1"), "0001348A:2 000B0000:0");
    }

    #[test]
    fn malformed_words_are_ignored() {
        let mut l = Loot::default();
        l.apply(P, "cont:1", 1, "zz:-1 0001348A -2 0001348A:x 123:-1 0001348A:99999999999999 0001348A:-1 base 0001348A:-5 0001348A:6");
        assert_eq!(l.max_words(P, "cont:1"), "0001348A:5");
        assert_eq!(l.max_words(P, "cont:other"), "");
    }

    #[test]
    fn a_pid_and_a_key_have_their_own_record() {
        let mut l = Loot::default();
        l.apply(P, "cont:1", 1, "0001348A:-3 base 0001348A:10");
        assert_eq!(l.max_words("bbbbbbbb22222222", "cont:1"), "");
        assert_eq!(l.max_words(P, "cont:2"), "");
    }

    #[test]
    fn sizes_are_bounded() {
        let mut l = Loot::default();
        let d: String = (0..1000u32).map(|i| format!("{i:08X}:-1 ")).collect();
        l.apply(P, "cont:1", 1, &d);
        assert_eq!(l.rec[&(P.to_string(), "cont:1".to_string())].len(), MAX_FORMS);
    }
}
