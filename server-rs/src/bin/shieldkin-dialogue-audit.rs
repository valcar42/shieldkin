//! The static dialogue audit (server-rs/src/dialogueaudit.rs): what the dialogue catalogue asks of the server that it does not serve.
//!
//!   shieldkin-dialogue-audit [--catalog <dir>] [--json <out.json>] [--top N]
//!
//! `--catalog`: the extracted game data (dialogue.txt, scripts/), default $SK_CATALOG, else ~/.cache/sk-allq/catalog. Read only.
use shieldkin_server::dialogueaudit::Audit;
use shieldkin_server::papyrus::model::Model;
use shieldkin_server::papyrus::vm::Vm;
use std::path::PathBuf;

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let mut catalog = std::env::var("SK_CATALOG").ok().map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".cache/sk-allq/catalog"));
    let (mut json, mut top) = (None::<PathBuf>, 20usize);
    let mut i = 1;
    while i < argv.len() {
        match (argv[i].as_str(), argv.get(i + 1)) {
            ("--catalog", Some(v)) => catalog = PathBuf::from(v),
            ("--json", Some(v)) => json = Some(PathBuf::from(v)),
            ("--top", Some(v)) => top = v.parse().unwrap_or(20),
            _ => {
                eprintln!("usage: shieldkin-dialogue-audit [--catalog <dir>] [--json <out.json>] [--top N]");
                std::process::exit(2);
            }
        }
        i += 2;
    }
    let text = match std::fs::read_to_string(catalog.join("dialogue.txt")) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("dialogue audit: no {}: {e}", catalog.join("dialogue.txt").display());
            std::process::exit(3);
        }
    };
    let d = sk_sim::ai::dialogue::Dialogue::parse(&text).unwrap_or_else(|e| {
        eprintln!("dialogue audit: {e}");
        std::process::exit(3)
    });
    let mut model = Model::default();
    let mut vm = Vm::new(Box::new(|_: &str| None));
    model.bind_natives(&mut vm);
    let scripts = catalog.join("scripts");
    let a = Audit::run(&d, scripts.is_dir().then_some(scripts.as_path()), &model);
    print!("{}", a.summary(top));
    if let Some(p) = json {
        std::fs::write(&p, a.json()).unwrap_or_else(|e| eprintln!("dialogue audit: write {}: {e}", p.display()));
        println!("json: {}", p.display());
    }
}
