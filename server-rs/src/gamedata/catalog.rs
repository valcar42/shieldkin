//! The quest catalogue and the Papyrus runtime's bindings (port of tools/re/quest_catalog.py:
//! `--server` -> quests.txt, `--bindings` -> bindings.txt; byte-identical outputs).

use super::esm::{bind_value, ctda_fields, latin1, u16_at, u32_at, vmad_scripts, zstring, OMap, Plugin, Script, VReader};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

const QUEST_TYPES: [&str; 12] =
    ["none", "main", "mages", "thieves", "darkbrotherhood", "companions", "misc", "daedric", "side", "civilwar", "dawnguard", "dragonborn"];

#[derive(Default)]
struct Alias {
    id: u32,
    location: bool,
    forced_ref: Option<u32>,
    unique_actor: Option<u32>,
    external_quest: Option<u32>,
    external_alias: Option<i32>,
    create: Option<u32>,
    create_at_alias: Option<i16>,
    create_in: bool, // ALCA flag 0x8000: created In the alias's inventory (else At it)
    forced_location: Option<u32>,
    from_alias: Option<u32>,
    keyword: Option<u32>,
    ref_type: Option<u32>,
    event: Option<String>,
    event_data: Option<String>,
    ctda: Vec<String>,
}

struct Fragment {
    stage: u16,
    entry: i32, // the stage's log entry it belongs to (the engine runs one entry per stage)
    script: String,
    function: String,
}

struct Vmad {
    scripts: Vec<Script>,
    fragments: Vec<Fragment>,
    alias_scripts: Vec<(i16, Vec<Script>)>,
}

struct Quest {
    form: u32,
    editor_id: String,
    kind: String,
    flags: u16,
    stages: Vec<u16>,
    vmad: Option<Result<Vmad, String>>,
    event: Option<String>,
    story_ctda: Vec<String>,
    aliases: Vec<Alias>,
    entries: Vec<(u16, Vec<String>)>, // each stage's log entries in order: (stage, conditions)
    startup: Vec<u16>,                // stages flagged Start Up (INDX flags bit 0x02): set when the quest starts
}

struct StoryNode {
    form: u32,
    kind: char,
    parent: u32,
    previous: u32,
    flags: u32,
    max_concurrent: u32,
    num_quests: u32,
    event: Option<String>,
    ctda: Vec<String>,
    quests: Vec<(u32, u32)>,
}

fn parse_vmad(pl: &Plugin, d: &[u8]) -> Result<Vmad, String> {
    let mut r = VReader::new(d);
    let (version, fmt) = (r.i16()?, r.i16()?);
    let mut out = Vmad { scripts: vmad_scripts(&mut r, pl, version, fmt)?, fragments: Vec::new(), alias_scripts: Vec::new() };
    if r.at_end() {
        return Ok(out);
    }
    r.i8()?;
    let count = r.u16()?;
    r.wstr()?; // fragment file
    for _ in 0..count {
        let (stage, _, entry, _) = (r.u16()?, r.i16()?, r.i32()?, r.i8()?);
        out.fragments.push(Fragment { stage, entry, script: r.wstr()?, function: r.wstr()? });
    }
    for _ in 0..r.u16()? {
        // alias object (in the quest's object format), then that alias's own VMAD header
        let alias = if fmt == 1 {
            let (_, a, _) = (r.u32()?, r.i16()?, r.u16()?);
            a
        } else {
            let (_, a, _) = (r.u16()?, r.i16()?, r.u32()?);
            a
        };
        let (av, af) = (r.i16()?, r.i16()?);
        out.alias_scripts.push((alias, vmad_scripts(&mut r, pl, av, af)?));
    }
    Ok(out)
}

fn parse_quest(pl: &Plugin, fid: u32, data: &[u8]) -> Quest {
    let mut q = Quest {
        form: pl.runtime_id(fid),
        editor_id: String::new(),
        kind: "none".into(),
        flags: 0,
        stages: Vec::new(),
        vmad: None,
        event: None,
        story_ctda: Vec::new(),
        aliases: Vec::new(),
        entries: Vec::new(),
        startup: Vec::new(),
    };
    let (mut in_stage, mut in_obj, mut alias) = (false, false, None::<usize>);
    let mut after_next = false; // quest-level conditions after NEXT are the Story Manager's (before it: dialogue)
    let rid = |d: &[u8]| pl.runtime_id(u32_at(d, 0));
    for (st, d) in super::esm::subrecords(data) {
        match &st {
            b"EDID" => q.editor_id = zstring(d),
            b"VMAD" => q.vmad = Some(parse_vmad(pl, d)),
            b"DNAM" if d.len() >= 12 && q.stages.is_empty() => {
                q.flags = u16_at(d, 0);
                q.kind = QUEST_TYPES.get(d[8] as usize).map_or_else(|| d[8].to_string(), |s| s.to_string());
            }
            b"ENAM" if !in_stage && alias.is_none() && d.len() >= 4 => q.event = Some(zstring(&d[..4])),
            b"NEXT" if !in_stage && alias.is_none() => after_next = true,
            b"CTDA" if after_next && !in_stage && !in_obj && alias.is_none() && d.len() >= 32 => q.story_ctda.push(ctda_fields(pl, d)),
            b"INDX" => {
                q.stages.push(u16_at(d, 0));
                if d.len() > 2 && d[2] & 0x02 != 0 {
                    q.startup.push(u16_at(d, 0));
                }
                in_stage = true;
            }
            b"QSDT" if in_stage && !in_obj => q.entries.push((*q.stages.last().unwrap_or(&0), Vec::new())),
            b"CTDA" if in_stage && !in_obj && alias.is_none() && d.len() >= 32 => {
                if let Some(e) = q.entries.last_mut() {
                    e.1.push(ctda_fields(pl, d));
                }
            }
            // A condition's string parameter (GetVMQuestVariable's variable name) follows it.
            b"CIS2" if in_stage && !in_obj && alias.is_none() => {
                if let Some(c) = q.entries.last_mut().and_then(|e| e.1.last_mut()) {
                    c.push_str(&format!(" var={}", zstring(d)));
                }
            }
            b"QOBJ" => in_obj = true,
            b"ALST" | b"ALLS" => {
                q.aliases.push(Alias { id: u32_at(d, 0), location: &st == b"ALLS", ..Default::default() });
                alias = Some(q.aliases.len() - 1);
                in_obj = false;
            }
            _ => {
                let Some(ai) = alias else { continue };
                let a = &mut q.aliases[ai];
                match &st {
                    b"ALFR" => a.forced_ref = Some(rid(d)),
                    b"ALUA" => a.unique_actor = Some(rid(d)),
                    b"ALCO" => a.create = Some(rid(d)),
                    b"ALCA" if d.len() >= 4 => {
                        a.create_at_alias = Some(super::esm::i16_at(d, 0));
                        a.create_in = u16::from_le_bytes([d[2], d[3]]) & 0x8000 != 0;
                    }
                    b"ALEQ" => a.external_quest = Some(rid(d)),
                    b"ALEA" => a.external_alias = Some(super::esm::i32_at(d, 0)),
                    b"ALFL" => a.forced_location = Some(rid(d)),
                    b"ALFA" => a.from_alias = Some(u32_at(d, 0)),
                    b"KNAM" => a.keyword = Some(rid(d)),
                    b"ALRT" => a.ref_type = Some(rid(d)),
                    b"ALFE" => a.event = Some(latin1(&d[..d.len().min(4)])),
                    b"ALFD" => a.event_data = Some(latin1(&d[..d.len().min(4)])),
                    b"CTDA" if d.len() >= 32 => a.ctda.push(ctda_fields(pl, d)),
                    b"ALED" => alias = None,
                    _ => {}
                }
            }
        }
    }
    q
}

fn parse_story_node(pl: &Plugin, typ: &[u8; 4], fid: u32, data: &[u8]) -> StoryNode {
    let mut n = StoryNode {
        form: pl.runtime_id(fid),
        kind: match typ {
            b"SMEN" => 'E',
            b"SMBN" => 'B',
            _ => 'Q',
        },
        parent: 0,
        previous: 0,
        flags: 0,
        max_concurrent: 0,
        num_quests: 0,
        event: None,
        ctda: Vec::new(),
        quests: Vec::new(),
    };
    for (st, d) in super::esm::subrecords(data) {
        match &st {
            b"PNAM" if d.len() >= 4 => n.parent = pl.runtime_id(u32_at(d, 0)),
            b"SNAM" if d.len() >= 4 => n.previous = pl.runtime_id(u32_at(d, 0)),
            b"CTDA" if d.len() >= 32 => n.ctda.push(ctda_fields(pl, d)),
            b"DNAM" if d.len() >= 4 => n.flags = u32_at(d, 0),
            b"XNAM" if d.len() >= 4 => n.max_concurrent = u32_at(d, 0),
            b"MNAM" if d.len() >= 4 => n.num_quests = u32_at(d, 0),
            b"ENAM" if d.len() >= 4 => n.event = Some(zstring(&d[..4])),
            b"NNAM" if d.len() >= 4 => n.quests.push((pl.runtime_id(u32_at(d, 0)), 0)),
            b"FNAM" if d.len() >= 4 && !n.quests.is_empty() => n.quests.last_mut().unwrap().1 = u32_at(d, 0),
            _ => {}
        }
    }
    n
}

/// What the catalogue holds, in load order with overrides applied.
pub struct Catalog {
    quests: BTreeMap<u32, Quest>,
    story: BTreeMap<u32, StoryNode>,
}

impl Catalog {
    pub fn extract(data_dir: &Path, order: &[String]) -> Result<Catalog, String> {
        let (mut quests, mut story) = (OMap::<u32, Quest>::new(), OMap::<u32, StoryNode>::new());
        for name in order {
            let path = data_dir.join(name);
            if !path.exists() {
                continue;
            }
            let pl = Plugin::open(&path, order).map_err(|e| format!("{name}: {e}"))?;
            pl.walk(&mut |r| match &r.typ {
                b"QUST" => {
                    let q = parse_quest(&pl, r.fid, &r.data);
                    quests.insert(q.form, q); // later plugins override earlier ones (normal load-order rules)
                }
                b"SMEN" | b"SMBN" | b"SMQN" => {
                    let n = parse_story_node(&pl, &r.typ, r.fid, &r.data);
                    story.insert(n.form, n);
                }
                _ => {}
            })?;
        }
        // (sorted by form id, like the reference's sort on the hex string)
        let quests = quests.into_items().into_iter().collect();
        let story = story.into_items().into_iter().collect();
        Ok(Catalog { quests, story })
    }

    pub fn summary(&self) -> String {
        let scripted = self.quests.values().filter(|q| matches!(q.vmad, Some(Ok(_)))).count();
        let fragments: usize = self.quests.values().filter_map(|q| q.vmad.as_ref()?.as_ref().ok()).map(|v| v.fragments.len()).sum();
        let errors = self.quests.values().filter(|q| matches!(q.vmad, Some(Err(_)))).count();
        format!(
            "{} quests; {} stages, {} aliases; scripts on {scripted} quests, {fragments} stage fragments, {errors} VMAD errors; {} Story Manager nodes",
            self.quests.len(),
            self.quests.values().map(|q| q.stages.len()).sum::<usize>(),
            self.quests.values().map(|q| q.aliases.len()).sum::<usize>(),
            self.story.len()
        )
    }

    /// quests.txt: id, type, flags, valid stages, editor id (what the server validates against).
    pub fn server_text(&self) -> String {
        let mut s = String::new();
        for q in self.quests.values() {
            let stages: Vec<String> = q.stages.iter().map(|x| x.to_string()).collect();
            let _ = writeln!(s, "Q {:08X} {} {} {} {}", q.form, q.kind, q.flags, stages.join(","), q.editor_id);
        }
        s
    }

    /// bindings.txt: everything the Papyrus runtime needs per scripted quest, then the Story Manager tree.
    /// stages.txt (Rust only; bindings.txt stays byte-identical to the Python reference): each stage's
    /// log entries with their conditions, and which entry each fragment belongs to. The engine runs the
    /// fragment of the first entry whose conditions pass, not every fragment of the stage.
    ///   Q <quest> / E <stage> <entry> / C <stage> <entry> <condition> / X <stage> <entry> <function>
    ///   / U <stage> (a start-up stage: the engine sets the lowest one when the quest starts; older caches have none)
    pub fn stages_text(&self) -> String {
        let mut s = String::new();
        let h = |v: u32| format!("{v:08X}");
        for q in self.quests.values() {
            let Some(Ok(v)) = &q.vmad else { continue };
            if v.fragments.is_empty() {
                continue;
            }
            let _ = writeln!(s, "Q {}", h(q.form));
            for u in &q.startup {
                let _ = writeln!(s, "U {u}");
            }
            let mut index: BTreeMap<u16, i32> = BTreeMap::new();
            for (stage, conds) in &q.entries {
                let k = index.entry(*stage).or_insert(0);
                let _ = writeln!(s, "E {stage} {k}");
                for c in conds {
                    let _ = writeln!(s, "C {stage} {k} {c}");
                }
                *k += 1;
            }
            for f in &v.fragments {
                let _ = writeln!(s, "X {} {} {}", f.stage, f.entry, f.function);
            }
        }
        s
    }

    pub fn bindings_text(&self) -> String {
        let mut s = String::new();
        let h = |v: u32| format!("{v:08X}");
        for q in self.quests.values() {
            let Some(Ok(v)) = &q.vmad else { continue };
            let _ = writeln!(s, "Q {} {}", h(q.form), if q.editor_id.is_empty() { "-" } else { &q.editor_id });
            if let Some(e) = &q.event {
                if !e.is_empty() {
                    let _ = writeln!(s, "SE {e}");
                }
            }
            for c in &q.story_ctda {
                let _ = writeln!(s, "SC {c}");
            }
            for sc in &v.scripts {
                let _ = writeln!(s, "S {}", sc.name);
                for (name, p) in &sc.props {
                    let _ = writeln!(s, "P {} {name} {}", sc.name, bind_value(p));
                }
            }
            for f in &v.fragments {
                let _ = writeln!(s, "F {} {} {}", f.stage, f.script, f.function);
            }
            for (alias, scripts) in &v.alias_scripts {
                for sc in scripts {
                    let _ = writeln!(s, "A {alias} {}", sc.name);
                    for (name, p) in &sc.props {
                        let _ = writeln!(s, "AP {alias} {} {name} {}", sc.name, bind_value(p));
                    }
                }
            }
            for a in &q.aliases {
                if let Some(r) = a.forced_ref {
                    let _ = writeln!(s, "L {} {}", a.id, h(r));
                } else if let Some(u) = a.unique_actor {
                    let _ = writeln!(s, "U {} {}", a.id, h(u));
                } else if let Some(x) = a.external_quest {
                    let _ = writeln!(s, "X {} {} {}", a.id, h(x), a.external_alias.unwrap_or(-1));
                } else if let Some(c) = a.create {
                    let _ = writeln!(s, "N {} {} {}{}", a.id, h(c), a.create_at_alias.map_or(-1, |v| v as i32), if a.create_in { " in" } else { "" });
                }
                if let Some(l) = a.forced_location {
                    let _ = writeln!(s, "LL {} {}", a.id, h(l));
                } else if a.location && a.from_alias.is_some() {
                    let _ = writeln!(s, "LA {} {} {}", a.id, a.from_alias.unwrap(), a.keyword.map_or("0".to_string(), h));
                }
                if let Some(rt) = a.ref_type {
                    let _ = writeln!(s, "RR {} {} {}", a.id, a.from_alias.map_or("-1".to_string(), |v| v.to_string()), h(rt));
                }
                if a.location {
                    let _ = writeln!(s, "LK {}", a.id);
                }
                if let Some(e) = &a.event {
                    if !e.is_empty() {
                        let data = a.event_data.as_deref().filter(|d| !d.is_empty()).unwrap_or("-").trim_end_matches('\0');
                        let _ = writeln!(s, "E {} {e} {}", a.id, if data.is_empty() { "-" } else { data });
                    }
                }
                for c in &a.ctda {
                    let _ = writeln!(s, "C {} {c}", a.id);
                }
            }
        }
        for n in self.story.values() {
            let _ = writeln!(
                s,
                "SM {} {} {} {} {} {} {} {}",
                h(n.form),
                n.kind,
                h(n.parent),
                h(n.previous),
                n.flags,
                n.event.as_deref().filter(|e| !e.is_empty()).unwrap_or("-"),
                n.max_concurrent,
                n.num_quests
            );
            for c in &n.ctda {
                let _ = writeln!(s, "SMC {} {c}", h(n.form));
            }
            for (quest, flags) in &n.quests {
                let _ = writeln!(s, "SMQ {} {} {flags}", h(n.form), h(*quest));
            }
        }
        s
    }
}
