//! Accounts and characters (docs/design/realm.md "Accounts and characters"), kept in the realm journal.
//!
//! - **An account is a key pair the game keeps**: a public id (16-64 hex digits, like Errand Skip's `pid`) and a secret
//!   (32-128 hex digits) in the player's ShieldKin folder. The realm stores SHA-256(salt + secret), never the secret. With
//!   open registration the first login of an unknown id creates the account; otherwise accounts come from the operator.
//! - **Characters belong to one account**, have realm-unique names (case-insensitive) and a numeric id that is never
//!   reused. Creating one is a request with an id: a retry gets the same character, never a second one.
//! - **What the realm remembers about a character** for R1 is a small whitelisted state (where they were, their
//!   level), last value wins; gold is the economy's (economy.rs).

use super::journal::{Journal, Record};
use super::sha256::{hex, sha256};
use std::collections::BTreeMap;

pub const MAX_CHARACTERS: usize = 4;
/// The character state a game may report (anything else is ignored).
pub const STATE_KEYS: &[&str] = &["space", "x", "y", "z", "level", "cell"];

#[derive(Debug, Clone)]
pub struct Account {
    pub id: String,
    salt: String,
    key: String,
    pub admin: bool,
    pub created: i64,
    pub characters: Vec<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Character {
    pub id: u64,
    pub account: String,
    pub name: String,
    pub created: i64,
    pub state: BTreeMap<String, String>,
}

#[derive(Default)]
pub struct Accounts {
    accounts: BTreeMap<String, Account>,
    characters: BTreeMap<u64, Character>,
    names: BTreeMap<String, u64>,          // lower-case name -> character
    creates: BTreeMap<String, u64>,        // "<account>/<req>" -> the character that request made
    next_char: u64,
}

pub fn valid_account(id: &str) -> bool {
    (16..=64).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_hexdigit())
}

pub fn valid_secret(s: &str) -> bool {
    (32..=128).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_hexdigit())
}

pub fn valid_req(r: &str) -> bool {
    (1..=40).contains(&r.len()) && r.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// Skyrim-ish names: 2-24 characters, letters (any script), spaces, apostrophes and hyphens; no leading/trailing space.
pub fn valid_name(n: &str) -> bool {
    let len = n.chars().count();
    (2..=24).contains(&len) && n.trim() == n && !n.contains("  ") && n.chars().all(|c| c.is_alphabetic() || c == ' ' || c == '\'' || c == '-')
}

fn key_of(salt: &str, secret: &str) -> String {
    hex(&sha256(format!("{salt}:{}", secret.to_ascii_lowercase()).as_bytes()))
}

impl Accounts {
    /// Replays one journal record (records of other kinds are ignored).
    pub fn apply(&mut self, r: &Record) {
        match r.kind.as_str() {
            "account" => {
                let (Some(id), Some(salt), Some(key)) = (r.get("id"), r.get("salt"), r.get("key")) else { return };
                self.accounts.insert(
                    id.to_string(),
                    Account { id: id.into(), salt: salt.into(), key: key.into(), admin: false, created: r.num("at").unwrap_or(0), characters: Vec::new() },
                );
            }
            "admin" => {
                if let Some(a) = r.get("id").and_then(|id| self.accounts.get_mut(id)) {
                    a.admin = r.get("on") == Some("1");
                }
            }
            "character" => {
                let (Some(id), Some(account), Some(name)) = (r.num("id"), r.get("account"), r.get("name")) else { return };
                let id = id as u64;
                if let Some(a) = self.accounts.get_mut(account) {
                    a.characters.push(id);
                }
                if let Some(req) = r.get("req") {
                    self.creates.insert(format!("{account}/{req}"), id);
                }
                self.names.insert(name.to_lowercase(), id);
                self.characters.insert(id, Character { id, account: account.into(), name: name.into(), created: r.num("at").unwrap_or(0), state: BTreeMap::new() });
                self.next_char = self.next_char.max(id);
            }
            "charstate" => {
                if let Some(c) = r.num("char").and_then(|id| self.characters.get_mut(&(id as u64))) {
                    for (k, v) in &r.fields {
                        if STATE_KEYS.contains(&k.as_str()) {
                            c.state.insert(k.clone(), v.clone());
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.get(id)
    }

    pub fn character(&self, id: u64) -> Option<&Character> {
        self.characters.get(&id)
    }

    pub fn characters(&self) -> impl Iterator<Item = &Character> {
        self.characters.values()
    }

    pub fn len(&self) -> (usize, usize) {
        (self.accounts.len(), self.characters.len())
    }

    /// Checks a login; with `register` an unknown account is created. -> (the account, whether it is new).
    pub fn login(&mut self, j: &mut Journal, id: &str, secret: &str, register: bool, now: i64, salt: String) -> Result<(&Account, bool), &'static str> {
        if !valid_account(id) || !valid_secret(secret) {
            return Err("malformed");
        }
        let id = id.to_ascii_lowercase();
        let known = self.accounts.get(&id).map(|a| key_of(&a.salt, secret) == a.key);
        if let Some(ok) = known {
            return if ok { Ok((&self.accounts[&id], false)) } else { Err("bad-secret") };
        }
        if !register {
            return Err("no-account");
        }
        let key = key_of(&salt, secret);
        let r = j.append("account", &[("id", id.clone()), ("salt", salt), ("key", key), ("at", now.to_string())]).map_err(|_| "unavailable")?;
        self.apply(&r);
        Ok((&self.accounts[&id], true))
    }

    /// Operator only (the command line or the GM console, never a game's request).
    pub fn set_admin(&mut self, j: &mut Journal, id: &str, on: bool) -> Result<(), &'static str> {
        let id = id.to_ascii_lowercase();
        let a = self.accounts.get(&id).ok_or("no-account")?;
        if a.admin == on {
            return Ok(());
        }
        let r = j.append("admin", &[("id", id), ("on", if on { "1" } else { "0" }.into())]).map_err(|_| "unavailable")?;
        self.apply(&r);
        Ok(())
    }

    /// A new character for `account`, once per request id. -> the character id.
    pub fn create(&mut self, j: &mut Journal, account: &str, req: &str, name: &str, now: i64) -> Result<u64, &'static str> {
        if !valid_req(req) {
            return Err("malformed");
        }
        let a = self.accounts.get(account).ok_or("no-account")?;
        if let Some(&id) = self.creates.get(&format!("{account}/{req}")) {
            // a retry: the same character, if it is the same request
            return if self.characters[&id].name == name { Ok(id) } else { Err("conflict") };
        }
        if !valid_name(name) {
            return Err("bad-name");
        }
        if self.names.contains_key(&name.to_lowercase()) {
            return Err("name-taken");
        }
        if a.characters.len() >= MAX_CHARACTERS {
            return Err("too-many");
        }
        let id = self.next_char + 1;
        let r = j
            .append("character", &[("id", id.to_string()), ("account", account.into()), ("name", name.into()), ("req", req.into()), ("at", now.to_string())])
            .map_err(|_| "unavailable")?;
        self.apply(&r);
        Ok(id)
    }

    /// Records what a game reports about its character (whitelisted keys, only what changed). -> whether anything was written.
    pub fn save_state(&mut self, j: &mut Journal, character: u64, kv: &[(String, String)]) -> Result<bool, &'static str> {
        let c = self.characters.get(&character).ok_or("no-character")?;
        let changed: Vec<(&str, String)> = kv
            .iter()
            .filter(|(k, v)| STATE_KEYS.contains(&k.as_str()) && v.len() <= 32 && c.state.get(k) != Some(v))
            .map(|(k, v)| (STATE_KEYS.iter().find(|s| **s == k.as_str()).copied().unwrap(), v.clone()))
            .collect();
        if changed.is_empty() {
            return Ok(false);
        }
        let mut fields = vec![("char", character.to_string())];
        fields.extend(changed);
        let r = j.append("charstate", &fields).map_err(|_| "unavailable")?;
        self.apply(&r);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::journal::tmp;
    use super::*;

    const A: &str = "a0000000000000a1";
    const SECRET: &str = "5ec2e75ec2e75ec2e75ec2e75ec2e75e";

    fn reopen(p: &std::path::Path) -> (Journal, Accounts) {
        let (j, rep) = Journal::open(p).unwrap();
        let mut a = Accounts::default();
        for r in &rep.records {
            a.apply(r);
        }
        (j, a)
    }

    #[test]
    fn accounts_and_characters_survive_a_restart_and_the_secret_is_checked() {
        let p = tmp("acct");
        {
            let (mut j, mut a) = reopen(&p);
            assert!(a.login(&mut j, A, SECRET, true, 1, "s1".into()).unwrap().1);
            assert_eq!(a.create(&mut j, A, "c1", "Freya Stormborn", 2), Ok(1));
            a.save_state(&mut j, 1, &[("space".into(), "0000003C".into()), ("x".into(), "1.5".into()), ("hp".into(), "999".into())]).unwrap();
            a.set_admin(&mut j, A, true).unwrap();
        }
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains(SECRET), "the secret itself is never stored");
        let (mut j, mut a) = reopen(&p);
        let (acct, new) = a.login(&mut j, A, SECRET, true, 3, "s2".into()).unwrap();
        assert!(!new && acct.admin);
        assert_eq!(acct.characters, vec![1]);
        let c = a.character(1).unwrap();
        assert_eq!(c.name, "Freya Stormborn");
        assert_eq!(c.state.get("space").map(String::as_str), Some("0000003C"));
        assert_eq!(c.state.get("hp"), None, "only whitelisted state is kept");
        assert_eq!(a.login(&mut j, A, "00000000000000000000000000000000", true, 4, "s3".into()).err(), Some("bad-secret"));
        assert_eq!(a.login(&mut j, "b0000000000000b2", SECRET, false, 4, "s4".into()).err(), Some("no-account"));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_retried_create_makes_one_character_and_names_are_unique() {
        let p = tmp("acct-create");
        let (mut j, mut a) = reopen(&p);
        a.login(&mut j, A, SECRET, true, 1, "s".into()).unwrap();
        assert_eq!(a.create(&mut j, A, "c1", "Bjorn", 2), Ok(1));
        assert_eq!(a.create(&mut j, A, "c1", "Bjorn", 3), Ok(1)); // the game never heard back
        assert_eq!(a.create(&mut j, A, "c1", "Sigrid", 3), Err("conflict"));
        assert_eq!(a.create(&mut j, A, "c2", "bjorn", 3), Err("name-taken"));
        assert_eq!(a.create(&mut j, A, "c3", " Bad", 3), Err("bad-name"));
        drop(j);
        let (mut j, mut a) = reopen(&p);
        assert_eq!(a.create(&mut j, A, "c1", "Bjorn", 9), Ok(1)); // ... even after a restart
        for (i, n) in ["Ulfric", "Lydia", "Aela"].iter().enumerate() {
            a.create(&mut j, A, &format!("n{i}"), n, 10).unwrap();
        }
        assert_eq!(a.create(&mut j, A, "n9", "Serana", 11), Err("too-many"));
        assert_eq!(a.len(), (1, 4));
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn unchanged_state_writes_nothing() {
        let mut j = Journal::memory();
        let mut a = Accounts::default();
        a.login(&mut j, A, SECRET, true, 1, "s".into()).unwrap();
        a.create(&mut j, A, "c1", "Freya", 1).unwrap();
        let kv = vec![("level".to_string(), "3".to_string())];
        assert_eq!(a.save_state(&mut j, 1, &kv), Ok(true));
        assert_eq!(a.save_state(&mut j, 1, &kv), Ok(false));
    }
}
