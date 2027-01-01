//! The economy service, first slice (docs/design/economy.md): gold as server records, moved only by transfers that are
//! written to the realm journal before they are true.
//!
//! - **Double entry.** Gold lives in *purses*: `char:<id>` (a character), `vendor:<form id>` (a merchant, R2),
//!   `escrow:<trade>` (gold held by a trade in flight, R2) and `sys:<name>` (the world's sources and sinks: `sys:loot`,
//!   `sys:quest`, `sys:vendor`, `sys:start`, `sys:gm`...). Every change is one transfer from one purse to another, so the
//!   sum over all purses is always 0; only `sys:` purses may go below 0 (a source's balance is minus what it minted).
//!   Opening the realm checks both (`verify`) and refuses to start if either fails.
//! - **Exactly once.** Every transfer carries an operation id chosen by whoever asked (`<account>/<request id>` for a
//!   game, `sys/...` for the server's own). The id is in the journal line, so after a retry, a lost reply or a server
//!   restart the same id gets the same receipt and nothing moves twice. The same id with different terms is refused
//!   (`conflict`). A refused transfer writes nothing; retrying it is evaluated afresh, which is safe because the refusal
//!   moved nothing.
//! - **Atomic.** A transfer is one journal line (debit and credit together): there is no state on disk in which one side
//!   happened and the other didn't. Multi-leg changes (a trade's two sides, a purchase's gold and item) are written as one
//!   record too (economy.md "Trades"), never as two transfers.
//! - **The audit log is the journal**: who asked (`by`), why (`reason`), when (`at`), both purses' balances after; the
//!   hash chain makes an edit or a deletion visible (journal.rs).

use super::journal::{Journal, Record};
use std::collections::{BTreeMap, BTreeSet};

/// The most one transfer may move (a sanity bound well under i64; Skyrim's own gold count is a 32-bit int).
pub const MAX_AMOUNT: u64 = 1_000_000_000;

#[derive(Debug, Clone, PartialEq)]
pub struct Receipt {
    pub seq: u64,
    pub op: String,
    pub from: String,
    pub to: String,
    pub amount: u64,
    pub reason: String,
    pub by: String,
    pub at: i64,
    pub from_after: i64,
    pub to_after: i64,
}

impl Receipt {
    /// One line of the human-readable audit (`shieldkin-server --realm-audit`).
    pub fn audit_line(&self) -> String {
        format!(
            "#{} at {} {} -> {} {} gold ({}) op {} by {} [after: {} {}, {} {}]",
            self.seq, self.at, self.from, self.to, self.amount, self.reason, self.op, self.by, self.from, self.from_after, self.to, self.to_after
        )
    }
}

/// Where an escrow (a give or a trade leg in custody) is. Open: asked, the giver's game has not yet said it removed the
/// item (nothing to return). Taken: removed from the giver, held by the server, owed to the receiver. Delivered: the
/// receiver's game added it and said so (final). Cancelled: ended before `taken` (nothing moved). Returning: cancelled
/// after `taken`, so owed back to the giver. Returned: the giver's game added it back (final).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscrowState {
    Open,
    Taken,
    Delivered,
    Cancelled,
    Returning,
    Returned,
}

impl EscrowState {
    pub fn name(self) -> &'static str {
        match self {
            EscrowState::Open => "open",
            EscrowState::Taken => "taken",
            EscrowState::Delivered => "delivered",
            EscrowState::Cancelled => "cancelled",
            EscrowState::Returning => "returning",
            EscrowState::Returned => "returned",
        }
    }
    fn from_name(n: &str) -> Option<EscrowState> {
        [EscrowState::Open, EscrowState::Taken, EscrowState::Delivered, EscrowState::Cancelled, EscrowState::Returning, EscrowState::Returned]
            .into_iter()
            .find(|s| s.name() == n)
    }
}

/// A give (or one leg of a trade) in custody. `from` and `to` are parties: a character purse in a realm, `pid:<hex>` (a
/// player's stable id, as errands.rs uses) in co-op. `asset` is `gold` or `form:<8 hex>` (extra data comes with R2).
#[derive(Debug, Clone, PartialEq)]
pub struct Escrow {
    pub op: String,
    pub from: String,
    pub to: String,
    pub asset: String,
    pub qty: u64,
    pub state: EscrowState,
    pub by: String,
    pub at: i64,
    /// What must follow the item to the other game (co-op: the quest aliases a quest object fills, `q:<quest hex>/<alias id>,...`);
    /// empty for an ordinary item. The service keeps it and hands it back with every delivery; it does not interpret it.
    pub meta: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryKind {
    /// The giver's game must remove it (and say `taken`).
    Take,
    /// The receiver's game must add it (and `ack`).
    Deliver,
    /// A cancelled give owed back: the giver's game adds it back (and `ack`).
    Return,
}

/// Something a game still has to apply; re-sent until acknowledged.
#[derive(Debug, Clone, PartialEq)]
pub struct Delivery {
    pub kind: DeliveryKind,
    pub op: String,
    pub party: String, // the game that must apply it
    pub other: String, // the other party (the giver of a Deliver)
    pub asset: String,
    pub qty: u64,
    pub meta: String,
}

pub fn valid_party(p: &str) -> bool {
    p.starts_with("pid:") && (8..=64).contains(&(p.len() - 4)) && p[4..].bytes().all(|b| b.is_ascii_hexdigit()) || valid_purse(p) && p.starts_with("char:")
}

pub fn valid_asset(a: &str) -> bool {
    a == "gold" || (a.len() == 13 && a.starts_with("form:") && a[5..].bytes().all(|b| b.is_ascii_hexdigit()) && &a[5..] != "00000000")
}

#[derive(Default)]
pub struct Economy {
    balances: BTreeMap<String, i64>,
    ops: BTreeMap<String, usize>, // op id -> its receipt in `history`
    history: Vec<Receipt>,
    escrows: BTreeMap<String, Escrow>,
}

pub fn char_purse(id: u64) -> String {
    format!("char:{id}")
}

/// Purse names: `char:<digits>`, `vendor:<8 hex>`, `escrow:<id>`, `sys:<lower-case name>`.
pub fn valid_purse(p: &str) -> bool {
    let Some((kind, rest)) = p.split_once(':') else { return false };
    match kind {
        "char" => !rest.is_empty() && rest.len() <= 12 && rest.bytes().all(|b| b.is_ascii_digit()),
        "vendor" => rest.len() == 8 && rest.bytes().all(|b| b.is_ascii_hexdigit()),
        "escrow" => (1..=64).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'/'),
        "sys" => (1..=24).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_lowercase() || b == b'.' || b == b'_'),
        _ => false,
    }
}

fn may_go_negative(p: &str) -> bool {
    p.starts_with("sys:")
}

pub fn valid_op(op: &str) -> bool {
    (3..=120).contains(&op.len()) && op.contains('/') && op.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'/' | b'.' | b':'))
}

impl Economy {
    /// Replays one journal record (records of other kinds are ignored).
    pub fn apply(&mut self, r: &Record) {
        if r.kind == "escrow" {
            self.apply_escrow(r);
            return;
        }
        if r.kind != "gold" {
            return;
        }
        let (Some(op), Some(from), Some(to), Some(amount)) = (r.get("op"), r.get("from"), r.get("to"), r.num("amount")) else { return };
        let amount = amount.max(0) as u64;
        let fa = {
            let b = self.balances.entry(from.to_string()).or_insert(0);
            *b -= amount as i64;
            *b
        };
        let ta = {
            let b = self.balances.entry(to.to_string()).or_insert(0);
            *b += amount as i64;
            *b
        };
        self.ops.insert(op.to_string(), self.history.len());
        self.history.push(Receipt {
            seq: r.seq,
            op: op.into(),
            from: from.into(),
            to: to.into(),
            amount,
            reason: r.get("reason").unwrap_or("").into(),
            by: r.get("by").unwrap_or("").into(),
            at: r.num("at").unwrap_or(0),
            from_after: fa,
            to_after: ta,
        });
    }

    fn apply_escrow(&mut self, r: &Record) {
        let (Some(op), Some(state)) = (r.get("op"), r.get("state").and_then(EscrowState::from_name)) else { return };
        if state == EscrowState::Open {
            if let (Some(from), Some(to), Some(asset), Some(qty)) = (r.get("from"), r.get("to"), r.get("asset"), r.num("qty")) {
                self.escrows.entry(op.to_string()).or_insert(Escrow {
                    op: op.into(),
                    from: from.into(),
                    to: to.into(),
                    asset: asset.into(),
                    qty: qty.max(0) as u64,
                    state,
                    by: r.get("by").unwrap_or("").into(),
                    at: r.num("at").unwrap_or(0),
                    meta: r.get("meta").unwrap_or("").into(),
                });
            }
        } else if let Some(e) = self.escrows.get_mut(op) {
            e.state = state;
        }
    }

    /// The realm's invariants: the purses sum to 0 and no purse but a `sys:` one is below 0.
    pub fn verify(&self) -> Result<(), String> {
        let sum: i128 = self.balances.values().map(|&v| v as i128).sum();
        if sum != 0 {
            return Err(format!("the purses sum to {sum}, not 0"));
        }
        if let Some((p, v)) = self.balances.iter().find(|(p, &v)| v < 0 && !may_go_negative(p)) {
            return Err(format!("{p} is at {v}"));
        }
        if self.ops.len() != self.history.len() {
            return Err(format!("{} transfers but {} distinct operation ids", self.history.len(), self.ops.len()));
        }
        Ok(())
    }

    pub fn balance(&self, purse: &str) -> i64 {
        self.balances.get(purse).copied().unwrap_or(0)
    }

    pub fn receipt(&self, op: &str) -> Option<&Receipt> {
        self.ops.get(op).map(|&i| &self.history[i])
    }

    /// Every transfer touching `purse`, oldest first.
    pub fn history(&self, purse: &str) -> impl Iterator<Item = &Receipt> {
        let p = purse.to_string();
        self.history.iter().filter(move |r| r.from == p || r.to == p)
    }

    /// Every transfer, oldest first (the whole audit).
    pub fn all(&self) -> impl Iterator<Item = &Receipt> {
        self.history.iter()
    }

    pub fn transfers(&self) -> usize {
        self.history.len()
    }

    /// Moves `amount` gold from `from` to `to` as operation `op`, asked by `by` for `reason`.
    /// -> the receipt and whether it was new (false: a retry of an operation already done; nothing moved this time).
    #[allow(clippy::too_many_arguments)]
    pub fn transfer(&mut self, j: &mut Journal, op: &str, from: &str, to: &str, amount: u64, reason: &str, by: &str, now: i64) -> Result<(Receipt, bool), &'static str> {
        if !valid_op(op) {
            return Err("malformed");
        }
        if let Some(r) = self.receipt(op) {
            return if r.from == from && r.to == to && r.amount == amount { Ok((r.clone(), false)) } else { Err("conflict") };
        }
        if !valid_purse(from) || !valid_purse(to) || reason.is_empty() || reason.len() > 64 {
            return Err("malformed");
        }
        if from == to {
            return Err("same-purse");
        }
        if amount == 0 || amount > MAX_AMOUNT {
            return Err("bad-amount");
        }
        if !may_go_negative(from) && self.balance(from) < amount as i64 {
            return Err("insufficient");
        }
        let r = j
            .append(
                "gold",
                &[
                    ("op", op.into()),
                    ("from", from.into()),
                    ("to", to.into()),
                    ("amount", amount.to_string()),
                    ("reason", reason.into()),
                    ("by", by.into()),
                    ("at", now.to_string()),
                ],
            )
            .map_err(|_| "unavailable")?;
        self.apply(&r);
        Ok((self.history.last().unwrap().clone(), true))
    }

    pub fn escrow(&self, op: &str) -> Option<&Escrow> {
        self.escrows.get(op)
    }

    pub fn escrows(&self) -> impl Iterator<Item = &Escrow> {
        self.escrows.values()
    }

    fn escrow_write(&mut self, j: &mut Journal, op: &str, state: EscrowState, extra: &[(&str, String)], now: i64) -> Result<(), &'static str> {
        let mut f: Vec<(&str, String)> = vec![("op", op.into()), ("state", state.name().into()), ("at", now.to_string())];
        f.extend(extra.iter().map(|(k, v)| (*k, v.clone())));
        let rec = j.append("escrow", &f).map_err(|_| "unavailable")?;
        self.apply_escrow(&rec);
        Ok(())
    }

    /// Opens an escrow: `from` gives `qty` of `asset` to `to`, operation `op` (asked by `by`). The giver's game is then
    /// asked to remove it. -> the escrow and whether it was new (false: a retry of the same terms; nothing was written).
    #[allow(clippy::too_many_arguments)]
    pub fn escrow_open(&mut self, j: &mut Journal, op: &str, from: &str, to: &str, asset: &str, qty: u64, by: &str, now: i64) -> Result<(Escrow, bool), &'static str> {
        self.escrow_open_meta(j, op, from, to, asset, qty, "", by, now)
    }

    /// `escrow_open` with what must follow the item (see `Escrow::meta`).
    #[allow(clippy::too_many_arguments)]
    pub fn escrow_open_meta(&mut self, j: &mut Journal, op: &str, from: &str, to: &str, asset: &str, qty: u64, meta: &str, by: &str, now: i64) -> Result<(Escrow, bool), &'static str> {
        if !valid_op(op) {
            return Err("malformed");
        }
        if let Some(e) = self.escrows.get(op) {
            return if e.from == from && e.to == to && e.asset == asset && e.qty == qty && e.meta == meta { Ok((e.clone(), false)) } else { Err("conflict") };
        }
        if meta.len() > 240 {
            return Err("malformed");
        }
        if !valid_party(from) || !valid_party(to) || !valid_asset(asset) {
            return Err("malformed");
        }
        if from == to {
            return Err("same-party");
        }
        if qty == 0 || qty > MAX_AMOUNT {
            return Err("bad-amount");
        }
        let mut fields = vec![("from", from.to_string()), ("to", to.to_string()), ("asset", asset.to_string()), ("qty", qty.to_string()), ("by", by.to_string())];
        if !meta.is_empty() {
            fields.push(("meta", meta.to_string()));
        }
        self.escrow_write(j, op, EscrowState::Open, &fields, now)?;
        Ok((self.escrows[op].clone(), true))
    }

    /// The giver's game removed it: the escrow holds it. Idempotent; refused once cancelled.
    pub fn escrow_taken(&mut self, j: &mut Journal, op: &str, now: i64) -> Result<(Escrow, bool), &'static str> {
        let e = self.escrows.get(op).ok_or("unknown")?;
        match e.state {
            EscrowState::Open | EscrowState::Cancelled => {
                // (a `taken` after a cancel: the item is gone from the giver, so it is in custody after all and owed on)
                self.escrow_write(j, op, EscrowState::Taken, &[], now)?;
                Ok((self.escrows[op].clone(), true))
            }
            EscrowState::Returning | EscrowState::Returned => Err("cancelled"),
            _ => Ok((e.clone(), false)),
        }
    }

    /// The receiver's game added it (an `ack`): final. A cancelled-after-taken escrow's `ack` (the giver's game added it
    /// back) ends as Returned. Idempotent.
    pub fn escrow_delivered(&mut self, j: &mut Journal, op: &str, now: i64) -> Result<(Escrow, bool), &'static str> {
        let e = self.escrows.get(op).ok_or("unknown")?;
        match e.state {
            EscrowState::Taken => {
                self.escrow_write(j, op, EscrowState::Delivered, &[], now)?;
                Ok((self.escrows[op].clone(), true))
            }
            EscrowState::Returning => {
                self.escrow_write(j, op, EscrowState::Returned, &[], now)?;
                Ok((self.escrows[op].clone(), true))
            }
            EscrowState::Delivered | EscrowState::Returned => Ok((e.clone(), false)),
            _ => Err("not-taken"),
        }
    }

    /// Ends a give. Before `taken` nothing moved, so there is nothing to return; after, the item is owed back to the giver.
    /// Refused once delivered.
    pub fn escrow_cancel(&mut self, j: &mut Journal, op: &str, why: &str, now: i64) -> Result<(Escrow, bool), &'static str> {
        let e = self.escrows.get(op).ok_or("unknown")?;
        let next = match e.state {
            EscrowState::Open => EscrowState::Cancelled,
            EscrowState::Taken => EscrowState::Returning,
            EscrowState::Delivered => return Err("delivered"),
            _ => return Ok((e.clone(), false)),
        };
        self.escrow_write(j, op, next, &[("why", why.chars().take(48).collect())], now)?;
        Ok((self.escrows[op].clone(), true))
    }

    /// What `party`'s game must still apply, oldest first: removals asked of it, deliveries to it, returns to it.
    pub fn owed(&self, party: &str) -> Vec<Delivery> {
        let mut out: Vec<(i64, Delivery)> = Vec::new();
        for e in self.escrows.values() {
            let d = |kind, party: &str, other: &str| Delivery { kind, op: e.op.clone(), party: party.into(), other: other.into(), asset: e.asset.clone(), qty: e.qty, meta: e.meta.clone() };
            match e.state {
                EscrowState::Open if e.from == party => out.push((e.at, d(DeliveryKind::Take, &e.from, &e.to))),
                EscrowState::Taken if e.to == party => out.push((e.at, d(DeliveryKind::Deliver, &e.to, &e.from))),
                EscrowState::Returning if e.from == party => out.push((e.at, d(DeliveryKind::Return, &e.from, &e.from))),
                _ => {}
            }
        }
        out.sort_by_key(|(at, d)| (*at, d.op.clone()));
        out.into_iter().map(|(_, d)| d).collect()
    }

    /// A game loaded a save that has applied exactly `applied` (tokens `t:<op>` removed, `d:<op>` added, `r:<op>` returned):
    /// whatever the record says it should have applied and the save has not is owed again, so a save from before a give
    /// can't keep the item the giver gave (their removal is replayed) nor lose the one the receiver was given (their
    /// delivery is replayed). In the order they must be applied: removals first.
    pub fn owed_after_load(&self, party: &str, applied: &BTreeSet<String>) -> Vec<Delivery> {
        let mut out = self.owed(party);
        for e in self.escrows.values() {
            let d = |kind, party: &str, other: &str| Delivery { kind, op: e.op.clone(), party: party.into(), other: other.into(), asset: e.asset.clone(), qty: e.qty, meta: e.meta.clone() };
            if e.from == party
                && matches!(e.state, EscrowState::Taken | EscrowState::Delivered | EscrowState::Returning | EscrowState::Returned)
                && !applied.contains(&format!("t:{}", e.op))
            {
                out.push(d(DeliveryKind::Take, &e.from, &e.to));
            }
            if e.from == party && matches!(e.state, EscrowState::Returned) && !applied.contains(&format!("r:{}", e.op)) {
                out.push(d(DeliveryKind::Return, &e.from, &e.from));
            }
            if e.to == party && e.state == EscrowState::Delivered && !applied.contains(&format!("d:{}", e.op)) {
                out.push(d(DeliveryKind::Deliver, &e.to, &e.from));
            }
        }
        // removals before additions, each op once per kind
        let mut seen = BTreeSet::new();
        out.retain(|d| seen.insert((d.op.clone(), d.kind as u8)));
        out.sort_by_key(|d| match d.kind {
            DeliveryKind::Take => 0,
            DeliveryKind::Deliver => 1,
            DeliveryKind::Return => 2,
        });
        out
    }

    /// Gold paid into `purse` for reasons starting `reason_prefix` since `since` (unix seconds): the rate caps
    /// (realm/mod.rs) read this.
    pub fn earned_since(&self, purse: &str, reason_prefix: &str, since: i64) -> u64 {
        self.history.iter().rev().take_while(|r| r.at >= since).filter(|r| r.to == purse && r.reason.starts_with(reason_prefix)).map(|r| r.amount).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::super::journal::tmp;
    use super::*;

    fn reopen(p: &std::path::Path) -> (Journal, Economy) {
        let (j, rep) = Journal::open(p).unwrap();
        let mut e = Economy::default();
        for r in &rep.records {
            e.apply(r);
        }
        e.verify().unwrap();
        (j, e)
    }

    fn seeded(p: &std::path::Path) -> (Journal, Economy) {
        let (mut j, mut e) = reopen(p);
        e.transfer(&mut j, "sys/start/1", "sys:start", "char:1", 100, "start", "server", 1).unwrap();
        e.transfer(&mut j, "sys/start/2", "sys:start", "char:2", 100, "start", "server", 1).unwrap();
        (j, e)
    }

    #[test]
    fn a_transfer_moves_gold_once_and_a_retry_gets_the_same_receipt() {
        let p = tmp("eco-retry");
        let (mut j, mut e) = seeded(&p);
        let (r1, new1) = e.transfer(&mut j, "a1/p1", "char:1", "char:2", 30, "pay", "a1", 5).unwrap();
        let (r2, new2) = e.transfer(&mut j, "a1/p1", "char:1", "char:2", 30, "pay", "a1", 6).unwrap();
        assert!(new1 && !new2);
        assert_eq!(r1, r2);
        assert_eq!((e.balance("char:1"), e.balance("char:2")), (70, 130));
        assert_eq!(e.transfer(&mut j, "a1/p1", "char:1", "char:2", 31, "pay", "a1", 6).err(), Some("conflict"));
        assert_eq!(e.transfer(&mut j, "a1/p1", "char:1", "char:3", 30, "pay", "a1", 6).err(), Some("conflict"));
        assert_eq!(e.transfers(), 3);
        e.verify().unwrap();
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_hundred_retries_across_restarts_move_the_gold_once() {
        let p = tmp("eco-restarts");
        drop(seeded(&p));
        for round in 0..10 {
            let (mut j, mut e) = reopen(&p);
            for _ in 0..10 {
                let (r, _) = e.transfer(&mut j, "a1/p1", "char:1", "char:2", 40, "pay", "a1", 100 + round).unwrap();
                assert_eq!((r.from_after, r.to_after), (60, 140), "the receipt is the original's");
            }
            assert_eq!((e.balance("char:1"), e.balance("char:2")), (60, 140));
        }
        let (_, e) = reopen(&p);
        assert_eq!(e.history("char:1").filter(|r| r.op == "a1/p1").count(), 1);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_crash_after_the_write_but_before_the_reply_is_answered_by_the_retry() {
        let p = tmp("eco-lost-reply");
        drop(seeded(&p));
        {
            let (mut j, mut e) = reopen(&p);
            let _ = e.transfer(&mut j, "a1/p1", "char:1", "char:2", 25, "pay", "a1", 5).unwrap();
            // the process dies here: the line is on disk, the game never heard back
        }
        let (mut j, mut e) = reopen(&p);
        let (r, new) = e.transfer(&mut j, "a1/p1", "char:1", "char:2", 25, "pay", "a1", 50).unwrap();
        assert!(!new);
        assert_eq!((r.at, e.balance("char:1"), e.balance("char:2")), (5, 75, 125));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_crash_mid_write_moves_nothing_and_the_retry_moves_it_once() {
        let p = tmp("eco-torn");
        drop(seeded(&p));
        {
            let (mut j, mut e) = reopen(&p);
            j.fail_after = Some(20); // the disk filled, or the power went, mid-line
            assert_eq!(e.transfer(&mut j, "a1/p1", "char:1", "char:2", 25, "pay", "a1", 5).err(), Some("unavailable"));
            assert_eq!((e.balance("char:1"), e.balance("char:2")), (100, 100), "nothing changed in memory either");
            // a poisoned journal refuses everything after, so nothing can be written after the torn line
            assert_eq!(e.transfer(&mut j, "a1/p2", "char:1", "char:2", 1, "pay", "a1", 5).err(), Some("unavailable"));
        }
        let (mut j, mut e) = reopen(&p);
        assert_eq!((e.balance("char:1"), e.balance("char:2")), (100, 100));
        let (_, new) = e.transfer(&mut j, "a1/p1", "char:1", "char:2", 25, "pay", "a1", 6).unwrap();
        assert!(new);
        drop(j);
        let (_, e) = reopen(&p);
        assert_eq!((e.balance("char:1"), e.balance("char:2")), (75, 125));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn nobody_spends_what_they_dont_have_and_only_the_worlds_purses_go_negative() {
        let mut j = Journal::memory();
        let mut e = Economy::default();
        e.transfer(&mut j, "sys/start/1", "sys:start", "char:1", 10, "start", "server", 1).unwrap();
        assert_eq!(e.transfer(&mut j, "a/1", "char:1", "char:2", 11, "pay", "a", 1).err(), Some("insufficient"));
        assert_eq!(e.transfer(&mut j, "a/2", "char:1", "char:1", 1, "pay", "a", 1).err(), Some("same-purse"));
        assert_eq!(e.transfer(&mut j, "a/3", "char:1", "char:2", 0, "pay", "a", 1).err(), Some("bad-amount"));
        assert_eq!(e.transfer(&mut j, "a/4", "char:1", "bank:2", 1, "pay", "a", 1).err(), Some("malformed"));
        assert_eq!(e.transfer(&mut j, "a/5", "char:1", "char:2", MAX_AMOUNT + 1, "pay", "a", 1).err(), Some("bad-amount"));
        // a refusal writes nothing, so the same id may succeed later, once
        e.transfer(&mut j, "sys/gm/1", "sys:gm", "char:1", 5, "gm", "gm", 2).unwrap();
        assert!(e.transfer(&mut j, "a/1", "char:1", "char:2", 11, "pay", "a", 3).is_ok());
        assert_eq!((e.balance("sys:start"), e.balance("sys:gm"), e.balance("char:1"), e.balance("char:2")), (-10, -5, 4, 11));
        e.verify().unwrap();
    }

    /// Two characters hammer each other with transfers, some retried, the server restarted at random points and some
    /// writes torn: at the end every op id moved gold at most once, the totals add up, and replay matches memory.
    #[test]
    fn a_storm_of_retries_restarts_and_torn_writes_never_dupes() {
        let p = tmp("eco-storm");
        drop(seeded(&p));
        let mut rng: u64 = 0x9E3779B97F4A7C15;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let mut done: BTreeMap<String, (String, String, u64)> = BTreeMap::new(); // op -> what it did (the model)
        let (mut j, mut e) = reopen(&p);
        for i in 0..2000u64 {
            let roll = next() % 100;
            if roll < 3 {
                drop(j);
                (j, e) = reopen(&p); // a restart
                continue;
            }
            if roll < 5 {
                j.fail_after = Some((next() % 60) as usize); // this write tears; the server must be restarted
            }
            // a new op, or a retry of an old one
            let op = if roll < 40 && i > 0 { format!("a/{}", next() % i) } else { format!("a/{i}") };
            let (from, to) = if next() % 2 == 0 { ("char:1", "char:2") } else { ("char:2", "char:1") };
            let (from, to, amount) = done.get(&op).map(|(f, t, a)| (f.clone(), t.clone(), *a)).unwrap_or((from.into(), to.into(), 1 + next() % 30));
            match e.transfer(&mut j, &op, &from, &to, amount, "pay", "a", i as i64) {
                Ok((_, true)) => assert!(done.insert(op, (from, to, amount)).is_none(), "an op moved gold twice"),
                Ok((r, false)) => assert_eq!(done.get(&op), Some(&(r.from.clone(), r.to.clone(), r.amount))),
                Err("unavailable") => {
                    drop(j);
                    (j, e) = reopen(&p);
                }
                Err(_) => {}
            }
        }
        drop(j);
        let (_, e) = reopen(&p);
        let mut want: BTreeMap<&str, i64> = BTreeMap::from([("char:1", 100), ("char:2", 100)]);
        for (f, t, a) in done.values() {
            *want.get_mut(f.as_str()).unwrap() -= *a as i64;
            *want.get_mut(t.as_str()).unwrap() += *a as i64;
        }
        assert_eq!((e.balance("char:1"), e.balance("char:2")), (want["char:1"], want["char:2"]));
        assert_eq!(e.balance("char:1") + e.balance("char:2"), 200);
        assert_eq!(e.transfers(), done.len() + 2);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn the_audit_shows_who_moved_what_and_why() {
        let mut j = Journal::memory();
        let mut e = Economy::default();
        e.transfer(&mut j, "sys/start/1", "sys:start", "char:1", 100, "start", "server", 1).unwrap();
        e.transfer(&mut j, "a1/p1", "char:1", "char:2", 30, "pay", "a1", 5).unwrap();
        let lines: Vec<String> = e.history("char:1").map(|r| r.audit_line()).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1], "#2 at 5 char:1 -> char:2 30 gold (pay) op a1/p1 by a1 [after: char:1 70, char:2 30]");
    }
}
