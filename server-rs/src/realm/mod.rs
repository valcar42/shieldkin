//! Realm: Shield-Kin's MMO mode without the story (docs/design/realm.md), first slice (R0).
//!
//! `shieldkin-server --realm <dir>` runs a persistent realm: the story runtime is off and story quests are refused
//! (`is_story_quest`), players log in to accounts and play characters that survive restarts, and gold is the economy
//! service's (economy.rs, docs/design/economy.md). Everything durable is one journal, `<dir>/realm.journal`
//! (journal.rs); the campaign files beside it (world.txt, ledger.txt) keep the shared world as in co-op.
//!
//! ModEvents in `shieldkin.realm`, answered here and never relayed (a game sends them to the server only):
//!   game -> server  login  "<account> <secret>"              hex ids the game keeps (accounts.rs)
//!                   create "<req> <name...>"                 a new character (once per request id)
//!                   play   "<character>"                     play one of this account's characters
//!                   state  "<key>=<value> ..."               where the character is, its level (whitelisted)
//!                   gold   ""                                the playing character's balance
//!                   pay    "<req> <to character> <amount>"   give gold to another character
//!                   earn   "<req> <amount> <source>"         R1 trust-but-audit: gold the game gained (loot, quest, vendor, misc)
//!                   spend  "<req> <amount> <sink>"           R1: gold the game lost (vendor, training, bounty, repair, fee, misc)
//!                   grant  "<req> <character> <amount> <reason...>"   realm admins only: gold from the GM's purse
//!   server -> game  welcome  "<account> <admin 0|1> <id>:<name>,..."  | denied "<why>" | replaced "" (logged in elsewhere)
//!                   created  "<req> <character> <name>"  | refused "<req> <why>"
//!                   playing  "<character> <name> <gold> <key>=<value>,..."
//!                   gold     "<character> <balance>"
//!                   paid     "<req> <amount> <balance>"   (pay, earn, spend, grant: the asker's purse after it)
//!                   received "<req> <from character> <amount> <balance>"   (to the payee, if online)
//! Names in replies are journal-escaped (%XX for spaces and the like). A reply is sent only after the change is on disk.

pub mod accounts;
pub mod economy;
pub mod journal;
pub mod sha256;

use accounts::Accounts;
use economy::{char_purse, Economy};
use journal::{enc, Journal};
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

pub const NS: &str = "shieldkin.realm";
/// Gold a new character starts with (from `sys:start`, once per character: op `sys/start/<id>`).
pub const START_GOLD: u64 = 100;
/// R1's trust-but-audit caps on what a game may report earning (economy.md "R1: reported gold").
pub const MAX_EARN_PER_OP: u64 = 5_000;
pub const MAX_EARN_PER_HOUR: u64 = 25_000;
const SOURCES: &[&str] = &["loot", "quest", "vendor", "misc"];
const SINKS: &[&str] = &["vendor", "training", "bounty", "repair", "fee", "misc"];

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Reply {
    pub to: u16,
    pub name: &'static str,
    pub payload: String,
}

/// Quest families that are story (off in a realm until quests get scopes, realm.md "What's on"). Prefixes are followed
/// by a digit unless marked `*` (any continuation).
const STORY_FAMILIES: &[(&str, &str)] = &[
    ("MQ", "the main quest (MQ00 setup, MQ101 Unbound ... MQ306)"),
    ("MQPaarthurnax*", "the main quest: Paarthurnax"),
    ("CW*", "the Civil War"),
    ("DLC1VQ", "Dawnguard's main quest"),
    ("DLC2MQ", "Dragonborn's main quest"),
    ("C0", "the Companions' questline (C00-C06)"),
    ("MG0", "the College of Winterhold's questline"),
    ("TG0", "the Thieves Guild's questline"),
    ("DB", "the Dark Brotherhood's questline"),
    ("DA", "the Daedric quests"),
    ("MS", "one-shot side quests (the world they change is shared: R4, with personal scope)"),
];

/// Whether a quest (by editor id) is story, refused in a realm. Radiant quests (CR*, MGR*, TGR*, Favor*), world
/// encounters (WE*), world interactions (WI*), dialogue and engine quests stay on.
pub fn is_story_quest(edid: &str) -> bool {
    STORY_FAMILIES.iter().any(|(p, _)| match p.strip_suffix('*') {
        Some(p) => edid.starts_with(p),
        None => edid.strip_prefix(p).and_then(|r| r.chars().next()).is_some_and(|c| c.is_ascii_digit()),
    })
}

struct Bound {
    account: String,
    character: Option<u64>,
}

pub struct Realm {
    journal: Journal,
    pub accounts: Accounts,
    pub economy: Economy,
    sessions: BTreeMap<u16, Bound>,
    /// An unknown account id logging in creates the account (R1 default; off: the operator adds accounts).
    pub open_registration: bool,
    pub refused: u64,
}

fn random_hex(bytes: usize) -> String {
    use std::io::Read;
    let mut b = vec![0u8; bytes];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_err() {
        // No /dev/urandom (Windows): the std hasher's per-process random keys, mixed with the time.
        use std::hash::{BuildHasher, Hasher};
        for (i, x) in b.iter_mut().enumerate() {
            let mut h = std::collections::hash_map::RandomState::new().build_hasher();
            h.write_usize(i);
            h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
            *x = h.finish() as u8;
        }
    }
    sha256::hex(&b)
}

impl Realm {
    /// Opens the realm in `dir` (or one kept only in memory). Fails, rather than start, on a damaged journal or an economy
    /// whose books don't balance.
    pub fn open(dir: Option<&Path>) -> io::Result<Realm> {
        let (journal, records) = match dir {
            Some(d) => {
                let (j, rep) = Journal::open(&d.join("realm.journal"))?;
                (j, rep.records)
            }
            None => (Journal::memory(), Vec::new()),
        };
        let mut r = Realm { journal, accounts: Accounts::default(), economy: Economy::default(), sessions: BTreeMap::new(), open_registration: true, refused: 0 };
        for rec in &records {
            r.accounts.apply(rec);
            r.economy.apply(rec);
        }
        r.economy.verify().map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("realm economy: {e}")))?;
        // A character created just before a crash may not have had its starting gold yet: the op id makes this exactly once.
        let ids: Vec<u64> = r.accounts.characters().map(|c| c.id).collect();
        for id in ids {
            r.start_gold(id, 0);
        }
        Ok(r)
    }

    fn start_gold(&mut self, character: u64, now: i64) {
        let _ = self.economy.transfer(&mut self.journal, &format!("sys/start/{character}"), "sys:start", &char_purse(character), START_GOLD, "start", "server", now);
    }

    pub fn summary(&self) -> String {
        let (a, c) = self.accounts.len();
        format!("{a} accounts, {c} characters, {} gold transfers, {} journal records", self.economy.transfers(), self.journal.next_seq() - 1)
    }

    /// Operator: make an account a realm admin (GM), or not.
    pub fn set_admin(&mut self, account: &str, on: bool) -> Result<(), &'static str> {
        self.accounts.set_admin(&mut self.journal, account, on)
    }

    /// The character a session is playing (the server's other services ask this).
    pub fn playing(&self, session: u16) -> Option<u64> {
        self.sessions.get(&session).and_then(|b| b.character)
    }

    /// A game left for good (not a dropped connection waiting to resume).
    pub fn on_leave(&mut self, session: u16) {
        self.sessions.remove(&session);
    }

    fn session_of_character(&self, character: u64) -> Option<u16> {
        self.sessions.iter().find(|(_, b)| b.character == Some(character)).map(|(&s, _)| s)
    }

    fn refuse(&mut self, to: u16, req: &str, why: &str) -> Vec<Reply> {
        self.refused += 1;
        vec![Reply { to, name: "refused", payload: format!("{req} {why}") }]
    }

    /// One event from the game on session `sender` at unix time `now`. -> the replies to send. Malformed or unknown events,
    /// and events before a login, produce a refusal or nothing; they never change anything.
    pub fn on_event(&mut self, sender: u16, event: &str, payload: &str, now: i64) -> Vec<Reply> {
        let t: Vec<&str> = payload.split_whitespace().collect();
        if event == "login" {
            let (Some(&id), Some(&secret)) = (t.first(), t.get(1)) else { return Vec::new() };
            let salt = random_hex(16);
            let (account, admin, chars) = match self.accounts.login(&mut self.journal, id, secret, self.open_registration, now, salt) {
                Ok((a, _)) => (a.id.clone(), a.admin, a.characters.clone()),
                Err(why) => {
                    self.refused += 1;
                    return vec![Reply { to: sender, name: "denied", payload: why.into() }];
                }
            };
            let mut out = Vec::new();
            // one game per account: a second login takes over (the first game is told and unbound)
            let others: Vec<u16> = self.sessions.iter().filter(|(&s, b)| s != sender && b.account == account).map(|(&s, _)| s).collect();
            for s in others {
                self.sessions.remove(&s);
                out.push(Reply { to: s, name: "replaced", payload: String::new() });
            }
            self.sessions.insert(sender, Bound { account: account.clone(), character: None });
            let list: Vec<String> = chars.iter().filter_map(|&c| self.accounts.character(c)).map(|c| format!("{}:{}", c.id, enc(&c.name))).collect();
            out.push(Reply { to: sender, name: "welcome", payload: format!("{account} {} {}", admin as u8, if list.is_empty() { "-".into() } else { list.join(",") }) });
            return out;
        }
        let Some(b) = self.sessions.get(&sender) else { return vec![Reply { to: sender, name: "denied", payload: "login-first".into() }] };
        let account = b.account.clone();
        let playing = b.character;
        match event {
            "create" => {
                let Some(&req) = t.first() else { return Vec::new() };
                let name = t[1..].join(" ");
                match self.accounts.create(&mut self.journal, &account, req, &name, now) {
                    Ok(id) => {
                        self.start_gold(id, now);
                        vec![Reply { to: sender, name: "created", payload: format!("{req} {id} {}", enc(&name)) }]
                    }
                    Err(why) => self.refuse(sender, req, why),
                }
            }
            "play" => {
                let Some(id) = t.first().and_then(|v| v.parse::<u64>().ok()) else { return Vec::new() };
                let Some(c) = self.accounts.character(id).filter(|c| c.account == account) else { return self.refuse(sender, "play", "not-yours") };
                let state: Vec<String> = c.state.iter().map(|(k, v)| format!("{k}={}", enc(v))).collect();
                let payload = format!("{id} {} {} {}", enc(&c.name), self.economy.balance(&char_purse(id)), if state.is_empty() { "-".into() } else { state.join(",") });
                // a character is played by one game at a time
                if let Some(s) = self.session_of_character(id).filter(|&s| s != sender) {
                    self.sessions.remove(&s);
                }
                if let Some(b) = self.sessions.get_mut(&sender) {
                    b.character = Some(id);
                }
                vec![Reply { to: sender, name: "playing", payload }]
            }
            _ => {
                let Some(me) = playing else { return vec![Reply { to: sender, name: "denied", payload: "play-first".into() }] };
                self.on_playing(sender, &account, me, event, &t, now)
            }
        }
    }

    fn on_playing(&mut self, sender: u16, account: &str, me: u64, event: &str, t: &[&str], now: i64) -> Vec<Reply> {
        let purse = char_purse(me);
        match event {
            "state" => {
                let kv: Vec<(String, String)> = t.iter().filter_map(|f| f.split_once('=')).map(|(k, v)| (k.to_string(), journal::dec(v))).collect();
                let _ = self.accounts.save_state(&mut self.journal, me, &kv);
                Vec::new()
            }
            "gold" => vec![Reply { to: sender, name: "gold", payload: format!("{me} {}", self.economy.balance(&purse)) }],
            "pay" | "earn" | "spend" | "grant" => {
                let Some(&req) = t.first() else { return Vec::new() };
                if !accounts::valid_req(req) {
                    return self.refuse(sender, req, "malformed");
                }
                let op = format!("{account}/{req}");
                let num = |i: usize| t.get(i).and_then(|v| v.parse::<u64>().ok());
                let (from, to, amount, reason) = match event {
                    "pay" => {
                        let (Some(to), Some(amount)) = (num(1), num(2)) else { return self.refuse(sender, req, "malformed") };
                        if self.accounts.character(to).is_none() {
                            return self.refuse(sender, req, "no-character");
                        }
                        (purse.clone(), char_purse(to), amount, "pay".to_string())
                    }
                    "earn" => {
                        let (Some(amount), Some(&src)) = (num(1), t.get(2)) else { return self.refuse(sender, req, "malformed") };
                        if !SOURCES.contains(&src) {
                            return self.refuse(sender, req, "bad-source");
                        }
                        // a retry of an earn already done must not be capped away
                        let retry = self.economy.receipt(&op).is_some();
                        if !retry && (amount > MAX_EARN_PER_OP || self.economy.earned_since(&purse, "earn.", now - 3600) + amount > MAX_EARN_PER_HOUR) {
                            println!("realm: {account} char {me} reported earning {amount} ({src}): over the cap, refused");
                            return self.refuse(sender, req, "over-cap");
                        }
                        (format!("sys:{src}"), purse.clone(), amount, format!("earn.{src}"))
                    }
                    "spend" => {
                        let (Some(amount), Some(&sink)) = (num(1), t.get(2)) else { return self.refuse(sender, req, "malformed") };
                        if !SINKS.contains(&sink) {
                            return self.refuse(sender, req, "bad-sink");
                        }
                        (purse.clone(), format!("sys:{sink}"), amount, format!("spend.{sink}"))
                    }
                    _ => {
                        if !self.accounts.account(account).is_some_and(|a| a.admin) {
                            return self.refuse(sender, req, "not-admin");
                        }
                        let (Some(to), Some(amount)) = (num(1), num(2)) else { return self.refuse(sender, req, "malformed") };
                        if self.accounts.character(to).is_none() {
                            return self.refuse(sender, req, "no-character");
                        }
                        let why = t[3..].join("_");
                        ("sys:gm".to_string(), char_purse(to), amount, format!("gm.{}", if why.is_empty() { "grant" } else { &why }).chars().take(64).collect::<String>())
                    }
                };
                match self.economy.transfer(&mut self.journal, &op, &from, &to, amount, &reason, account, now) {
                    Ok((r, fresh)) => {
                        let mine = if r.from == purse { r.from_after } else if r.to == purse { r.to_after } else { self.economy.balance(&purse) };
                        let mut out = vec![Reply { to: sender, name: "paid", payload: format!("{req} {amount} {mine}") }];
                        if fresh && (event == "pay" || event == "grant") {
                            let payee: u64 = to[5..].parse().unwrap_or(0);
                            if let Some(s) = self.session_of_character(payee).filter(|&s| s != sender) {
                                out.push(Reply { to: s, name: "received", payload: format!("{req} {me} {amount} {}", r.to_after) });
                            }
                        }
                        out
                    }
                    Err(why) => self.refuse(sender, req, why),
                }
            }
            _ => Vec::new(),
        }
    }
}

/// A ModEvent from the server in this namespace, as the games decode it (sk::net::Encode(ModEvent)).
pub fn encode(name: &str, payload: &str) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(20u16.to_le_bytes());
    v.extend(0u16.to_le_bytes()); // (the server)
    v.extend(0xFFFFu16.to_le_bytes());
    for s in [NS, name, payload] {
        v.extend((s.len() as u16).to_le_bytes());
        v.extend(s.as_bytes());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::journal::tmp;
    use super::*;

    const FREYA: &str = "f00000000000000a";
    const BJORN: &str = "b00000000000000b";
    const KEY_F: &str = "11111111111111111111111111111111";
    const KEY_B: &str = "22222222222222222222222222222222";

    fn one(r: Vec<Reply>) -> Reply {
        assert_eq!(r.len(), 1, "{r:?}");
        r.into_iter().next().unwrap()
    }

    /// Freya (session 1) and Bjorn (session 2) log in, each make a character and play it.
    fn two_playing(realm: &mut Realm) {
        assert_eq!(one(realm.on_event(1, "login", &format!("{FREYA} {KEY_F}"), 10)).name, "welcome");
        assert_eq!(one(realm.on_event(2, "login", &format!("{BJORN} {KEY_B}"), 10)).name, "welcome");
        assert_eq!(one(realm.on_event(1, "create", "c1 Freya", 11)).payload, "c1 1 Freya");
        assert_eq!(one(realm.on_event(2, "create", "c1 Bjorn Ironside", 11)).payload, "c1 2 Bjorn%20Ironside");
        assert_eq!(one(realm.on_event(1, "play", "1", 12)).payload, "1 Freya 100 -");
        assert_eq!(one(realm.on_event(2, "play", "2", 12)).payload, "2 Bjorn%20Ironside 100 -");
    }

    #[test]
    fn story_quests_are_refused_and_radiant_and_world_quests_are_not() {
        for q in ["MQ101", "MQ00", "MQ305", "MQPaarthurnax", "CW01", "CWMission03", "DLC1VQ01", "DLC2MQ02", "C00", "MG01", "TG00", "DB05", "DA16", "MS13"] {
            assert!(is_story_quest(q), "{q}");
        }
        for q in ["MQKillDragon", "CR04", "MGR20", "TGRHC", "FavorJobsBeggars", "WE19", "WIDragonKillWatch", "DialogueWhiterun", "BQ01", "DBRecurring", "DLC1RH01", "MSAmbush"] {
            assert!(!is_story_quest(q), "{q}");
        }
    }

    #[test]
    fn characters_and_gold_survive_a_restart_and_a_character_is_played_by_one_game() {
        let dir = tmp("realm-restart");
        let dir = dir.parent().unwrap();
        {
            let mut realm = Realm::open(Some(dir)).unwrap();
            two_playing(&mut realm);
            realm.on_event(1, "state", "space=0000003C x=-1234.5 y=88 level=3 godmode=1", 13);
            assert_eq!(realm.on_event(1, "pay", "p1 2 40", 14)[0].name, "paid");
        }
        let mut realm = Realm::open(Some(dir)).unwrap();
        // a new session after the restart: log in again, and the character is as it was
        let w = one(realm.on_event(5, "login", &format!("{FREYA} {KEY_F}"), 20));
        assert_eq!(w.payload, format!("{FREYA} 0 1:Freya"));
        assert_eq!(one(realm.on_event(5, "play", "1", 21)).payload, "1 Freya 60 level=3,space=0000003C,x=-1234.5,y=88");
        assert_eq!(realm.economy.balance("char:2"), 140);
        // the retried payment after the restart is the same payment
        assert_eq!(one(realm.on_event(5, "pay", "p1 2 40", 22)).payload, "p1 40 60");
        assert_eq!(realm.economy.balance("char:2"), 140);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_payment_tells_the_payee_once_and_a_retry_changes_nothing() {
        let mut realm = Realm::open(None).unwrap();
        two_playing(&mut realm);
        let r = realm.on_event(1, "pay", "p1 2 30", 20);
        assert_eq!(r, vec![Reply { to: 1, name: "paid", payload: "p1 30 70".into() }, Reply { to: 2, name: "received", payload: "p1 1 30 130".into() }]);
        let r = realm.on_event(1, "pay", "p1 2 30", 21);
        assert_eq!(r, vec![Reply { to: 1, name: "paid", payload: "p1 30 70".into() }]);
        assert_eq!(one(realm.on_event(1, "pay", "p1 2 31", 21)).payload, "p1 conflict");
        assert_eq!(one(realm.on_event(1, "pay", "p2 2 71", 21)).payload, "p2 insufficient");
        assert_eq!(one(realm.on_event(1, "pay", "p3 99 1", 21)).payload, "p3 no-character");
        assert_eq!(one(realm.on_event(2, "gold", "", 22)).payload, "2 130");
        // two accounts using the same request id are two different operations
        assert_eq!(realm.on_event(2, "pay", "p1 1 5", 23)[0].payload, "p1 5 125");
        assert_eq!(realm.economy.balance("char:1"), 75);
        realm.economy.verify().unwrap();
    }

    #[test]
    fn nothing_happens_before_a_login_and_a_character_isnt_anyone_elses() {
        let mut realm = Realm::open(None).unwrap();
        assert_eq!(one(realm.on_event(1, "create", "c1 Freya", 1)).payload, "login-first");
        two_playing(&mut realm);
        assert_eq!(one(realm.on_event(1, "play", "2", 2)).payload, "play not-yours");
        assert_eq!(one(realm.on_event(3, "login", &format!("{FREYA} {KEY_B}"), 3)), Reply { to: 3, name: "denied", payload: "bad-secret".into() });
        assert_eq!(one(realm.on_event(3, "pay", "p1 2 1", 3)).payload, "login-first");
        let mut fresh = Realm::open(None).unwrap();
        fresh.on_event(1, "login", &format!("{FREYA} {KEY_F}"), 1);
        assert_eq!(one(fresh.on_event(1, "gold", "", 1)).payload, "play-first");
    }

    #[test]
    fn a_second_login_takes_over_the_account() {
        let mut realm = Realm::open(None).unwrap();
        two_playing(&mut realm);
        let r = realm.on_event(7, "login", &format!("{FREYA} {KEY_F}"), 30);
        assert_eq!(r[0], Reply { to: 1, name: "replaced", payload: String::new() });
        assert_eq!(r[1].name, "welcome");
        assert_eq!(one(realm.on_event(1, "pay", "p1 2 1", 31)).payload, "login-first");
        assert_eq!(realm.playing(1), None);
    }

    #[test]
    fn reported_earnings_are_capped_and_spending_needs_the_gold() {
        let mut realm = Realm::open(None).unwrap();
        two_playing(&mut realm);
        assert_eq!(one(realm.on_event(1, "earn", "e1 250 loot", 100)).payload, "e1 250 350");
        assert_eq!(one(realm.on_event(1, "earn", "e1 250 loot", 101)).payload, "e1 250 350"); // a retry
        assert_eq!(one(realm.on_event(1, "earn", "e2 5001 loot", 102)).payload, "e2 over-cap");
        assert_eq!(one(realm.on_event(1, "earn", "e3 5 theft", 102)).payload, "e3 bad-source");
        for i in 0..4 {
            assert_eq!(one(realm.on_event(1, "earn", &format!("x{i} 5000 quest"), 200 + i)).name, "paid");
        }
        // 250 + 20,000 earned this hour: 4,750 more is the most
        assert_eq!(one(realm.on_event(1, "earn", "x9 4751 quest", 300)).payload, "x9 over-cap");
        assert_eq!(one(realm.on_event(1, "earn", "x9 4750 quest", 300)).name, "paid");
        assert_eq!(one(realm.on_event(1, "earn", "y1 1 quest", 3700)).payload, "y1 over-cap");
        assert_eq!(one(realm.on_event(1, "earn", "y1 1 quest", 3801)).name, "paid"); // the first earns are over an hour old
        assert_eq!(one(realm.on_event(2, "spend", "s1 101 vendor", 400)).payload, "s1 insufficient");
        assert_eq!(one(realm.on_event(2, "spend", "s1 60 vendor", 400)).payload, "s1 60 40");
        assert_eq!(realm.economy.balance("sys:vendor"), 60);
        realm.economy.verify().unwrap();
    }

    #[test]
    fn only_realm_admins_grant_gold_and_every_grant_is_audited() {
        let dir = tmp("realm-gm");
        let dir = dir.parent().unwrap();
        let mut realm = Realm::open(Some(dir)).unwrap();
        two_playing(&mut realm);
        assert_eq!(one(realm.on_event(2, "grant", "g1 2 1000 because", 5)).payload, "g1 not-admin");
        realm.set_admin(FREYA, true).unwrap();
        let r = realm.on_event(1, "grant", "g1 2 500 event prize", 6);
        assert_eq!(r[1], Reply { to: 2, name: "received", payload: "g1 1 500 600".into() });
        let audit: Vec<String> = realm.economy.history("char:2").map(|r| r.audit_line()).collect();
        assert!(audit.last().unwrap().contains("sys:gm -> char:2 500 gold (gm.event_prize) op f00000000000000a/g1 by f00000000000000a"), "{audit:?}");
        drop(realm);
        let realm = Realm::open(Some(dir)).unwrap();
        assert!(realm.accounts.account(FREYA).unwrap().admin);
        assert_eq!(realm.economy.balance("sys:gm"), -500);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_character_made_just_before_a_crash_gets_its_starting_gold_once() {
        let dir = tmp("realm-start");
        let dir = dir.parent().unwrap();
        {
            // the character line is written; the server dies before the starting gold
            let (mut j, _) = Journal::open(&dir.join("realm.journal")).unwrap();
            let mut a = Accounts::default();
            a.login(&mut j, FREYA, KEY_F, true, 1, "s".into()).unwrap();
            a.create(&mut j, FREYA, "c1", "Freya", 1).unwrap();
        }
        for _ in 0..3 {
            let realm = Realm::open(Some(dir)).unwrap();
            assert_eq!(realm.economy.balance("char:1"), START_GOLD as i64);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_realm_whose_books_dont_balance_does_not_open() {
        let dir = tmp("realm-books");
        let dir = dir.parent().unwrap();
        {
            // a journal written by hand (or a bug): gold out of nowhere into a character, chain intact
            let (mut j, _) = Journal::open(&dir.join("realm.journal")).unwrap();
            j.append("gold", &[("op", "x/1".into()), ("from", "char:9".into()), ("to", "char:1".into()), ("amount", "5".into())]).unwrap();
        }
        let e = Realm::open(Some(dir)).err().expect("refused");
        assert!(e.to_string().contains("char:9 is at -5"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_server_encodes_events_the_games_decode() {
        let b = encode("paid", "p1 30 70");
        let e = crate::world::decode(&b).unwrap();
        assert_eq!((e.ns.as_str(), e.name.as_str(), e.payload.as_str()), (NS, "paid", "p1 30 70"));
    }
}
