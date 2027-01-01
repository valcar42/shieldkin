//! mq-run round 397: `shieldkin-path-setters <catalogue dir> <path file>`: the server's setters of each next stage of the main-quest
//! path, one line each on stdout (story/pathsetters.rs; tools/re/path_setters_dump.sh writes tools/linux/path_setters_server.txt).
//! (r550) `shieldkin-path-setters <catalogue dir> --all`: every setter the server knows for every bound quest's stages
//! (`Q <quest> <stage> <setter text>`, Story::all_setters): the path generator's evidence for stages not yet on the path
//! (path_setters_dump.sh --all writes tools/linux/quest_setters_server.txt; tools/linux/gym/path_gaps.py reads it).
use shieldkin_server::story::{pathsetters, Story};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() != 3 {
        eprintln!("usage: shieldkin-path-setters <catalogue dir> <path file | --all>");
        std::process::exit(2);
    }
    let mut st = Story::load(std::path::Path::new(&a[1])).unwrap_or_else(|e| panic!("the story does not load from {}: {e}", a[1]));
    if a[2] == "--all" {
        for l in st.all_setters() {
            println!("{l}");
        }
        return;
    }
    let path = pathsetters::read_path(&std::fs::read_to_string(&a[2]).unwrap_or_else(|e| panic!("{}: {e}", a[2])));
    for l in st.path_setters(&path) {
        println!("{l}");
    }
}
