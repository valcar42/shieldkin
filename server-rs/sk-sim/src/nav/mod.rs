//! Navigation on Skyrim's own navmeshes with the engine's own search, decompiled from SkyrimVR.exe 1.4.15 (docs/re/AI.md 7.2
//! onwards): the navmesh data the exporter writes (`mesh`), which triangle a point is on (`locate`), the triangle A* with its
//! 20-bucket open list (`astar`) and the request's cost filter (`cost`), and the path request that ties them to Travel's
//! path states (`path`). Everything here is deterministic: `BTreeMap`s, f32 + - * / sqrt in the engine's operation order, no
//! `HashMap`, no FMA. What is not decompiled yet is listed at the top of `path.rs` and in AI.md 7.2; it stays out.
pub mod around;
pub mod astar;
pub mod cost;
pub mod drops;
pub mod ends;
pub mod flee;
pub mod follow;
pub mod furniture;
pub mod ground;
pub mod infos;
pub mod reach;
pub mod locate;
pub mod mesh;
pub mod mover;
pub mod path;
pub mod probe;
pub mod ray;
pub mod region;
pub mod route;
pub mod slice;
pub mod sections;
pub mod smooth;
pub mod sknav;
pub mod store;
pub mod wander;

pub use mesh::{NavMesh, NavSet};
