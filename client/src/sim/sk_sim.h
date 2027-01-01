// The C ABI of sk-sim (server-rs/sk-sim/src/ffi.rs): the deterministic world sim the server runs, linked into the
// plugin for local prediction (docs/design/replication.md section 1e). Plain C so the plugin never sees a Rust type.
// Inputs, snapshots and logs cross as the sim's canonical byte encoding (server-rs/sk-sim/src/codec.rs).
#pragma once
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SkSim SkSim;

typedef struct SkEntityView
{
	uint8_t  kind;  // 1 player, 2 npc, 3 door, 4 prop
	uint32_t form;
	float    pos[3];
	float    yaw;
	float    vel[3];
	float    health;
	uint32_t flags;  // 1 open, 2 dead, 4 locked, 8 grounded, 16 run, 32 dynamic
	uint8_t  ai_mode;
} SkEntityView;

// kind: 1 joined(a client, b entity), 2 left, 3 door(a door, b by, c open), 4 refused(a client, b why, c input seq),
// 5 swing(a by, b target, c hit tick), 6 hit(a by, b target, f damage, g health), 7 miss(a by, b target),
// 8 cell(a entity, b door, c cell), 9 trigger(a volume, b who, c enter), 10 activated(a target, b by),
// 11 ragdoll(a entity, c knocked: 1 a knock-down, 0 a death)
typedef struct SkEvent
{
	uint64_t tick;
	uint32_t seq;
	uint8_t  kind;
	uint32_t a;
	uint32_t b;
	uint64_t c;
	float    f;
	float    g;
} SkEvent;

uint64_t sk_sim_hash(void);  // SIM_HASH: the plugin's sim must be the server's (checked on connect)
uint32_t sk_sim_tick_hz(void);

SkSim* sk_sim_new(uint64_t seed);
SkSim* sk_sim_from_snapshot(const uint8_t* snap, size_t len);
void   sk_sim_free(SkSim* sim);
bool   sk_sim_set_cell(SkSim* sim, const char* npz_path);  // the region's collision (a <site>-col.npz); false if it can't load

bool     sk_sim_apply(SkSim* sim, const uint8_t* input, size_t len);  // one encoded input
void     sk_sim_step(SkSim* sim, uint32_t n);
uint64_t sk_sim_tick(const SkSim* sim);
uint64_t sk_sim_state_at(const SkSim* sim, uint64_t tick);           // state hash at a tick (now or 2 s of history); 0 unknown
size_t   sk_sim_snapshot(const SkSim* sim, uint8_t* out, size_t cap);  // returns the size needed
int32_t  sk_sim_rewind(SkSim* sim, const uint8_t* snap, size_t len);   // 1 corrected, 0 agreed, -1 bad snapshot
bool     sk_sim_entity(const SkSim* sim, uint32_t id, SkEntityView* out);
size_t   sk_sim_events(SkSim* sim, SkEvent* out, size_t cap);          // drains up to cap; out == NULL returns the count
uint64_t sk_sim_corrections(const SkSim* sim);

// A whole log replayed in the Open world, or in a cell's collision; writes the per-tick state hashes, returns the tick count.
size_t sk_sim_replay_log(const uint8_t* log, size_t len, uint64_t* trail, size_t cap);
size_t sk_sim_replay_log_cell(const uint8_t* log, size_t len, const char* npz_path, uint64_t* trail, size_t cap);

size_t sk_sim_encode_move(uint64_t tick, uint64_t seq, uint32_t client, uint32_t entity, float fwd, float strafe, float yaw, bool run, uint8_t* out, size_t cap);
size_t sk_sim_encode_activate(uint64_t tick, uint64_t seq, uint32_t client, uint32_t entity, uint32_t target, uint8_t* out, size_t cap);
size_t sk_sim_encode_swing(uint64_t tick, uint64_t seq, uint32_t client, uint32_t entity, uint32_t target, uint8_t* out, size_t cap);

// ---- the game's half of the sim protocol (server-rs/sk-sim/src/client.rs; the server's is server-rs/src/simhost.rs) ----
// The plugin forwards `shieldkin.sim` ModEvents in, sends what next_outgoing gives as `shieldkin.sim` ModEvents, calls
// update every frame, reports its player's door activations and swings, and shows the effects.

typedef struct SkClient SkClient;

typedef struct SkEffect
{
	uint8_t  kind;  // 1 door (form, open, rollback), 2 swing (form = target), 3 hit (by, form = target, health), 4 miss (predicted);
	                // 5 shout fired (by, form = the SHOU, open = the word 0..2, rollback = this game's player, health = recovery s),
	                // 7 struck (by, form = the reference); the settled combat outcomes (the server's): 10 hit, 11 miss,
	                // 12 stagger (a shout's too), 13 recoil, 14 block, 15 death, 16 undo (ffi.rs)
	uint32_t form;
	uint32_t by;
	uint8_t  open;
	uint8_t  rollback;
	float    health;
	float    damage;     // combat hit (kind 10)
	float    magnitude;  // stagger magnitude (kinds 10, 12)
	uint8_t  hit_kind;   // 0 light, 1 power, 2 bash, 3 power bash, 4 spell
	uint8_t  blocked;
	uint8_t  flag;       // recoil: large; block: on
} SkEffect;

typedef struct SkClientStats
{
	uint8_t  ready;      // predicting (connected, and the local world is the server's)
	uint8_t  connected;  // connected to the server's sim (following it, predicting or not)
	uint8_t  refused;
	float    rtt_ms;
	uint64_t relays;
	uint64_t hash_checks;
	uint64_t hash_mismatches;
	uint64_t corrections;
	double   predicting_s;  // seconds connected and predicting
	double   following_s;   // seconds connected but following (this game's world isn't the server's: no prediction, no hash checks)
} SkClientStats;

SkClient* sk_client_new(const char* npz_path);  // npz_path: the region's collision cache, or NULL
void      sk_client_free(SkClient* c);
size_t    sk_client_hello(SkClient* c, double now_s, uint8_t* out, size_t cap);  // the `hello` payload; returns the size needed
void      sk_client_on_event(SkClient* c, const char* name, const char* payload, double now_s);
void      sk_client_update(SkClient* c, double now_s);
bool      sk_client_activate(SkClient* c, uint32_t door_form, double now_s);  // true: sent (and predicted when ready) for a server-driven door
bool      sk_client_swing(SkClient* c, uint32_t target_form, double now_s);   // true: predicted (a server-driven actor)
uint8_t   sk_client_shout_words(const SkClient* c, uint32_t shout);  // the words the server gave this player (0: shout as vanilla)
bool      sk_client_shout(SkClient* c, uint32_t shout, uint32_t held_ms, float yaw, float pitch, double now_s);  // true: sent
bool      sk_client_attack(SkClient* c, uint32_t target_form, uint8_t kind, bool left, double now_s);  // Attack (input 16): true sent
bool      sk_client_block(SkClient* c, bool on, double now_s);  // Block (input 17), the guard up or down: true sent (predicted when ready)
bool      sk_client_is_driven(const SkClient* c, uint32_t form);
int32_t   sk_client_next_outgoing(SkClient* c, uint8_t* name, size_t name_cap, uint8_t* payload, size_t payload_cap);  // 1, 0 none, -1 too small
bool      sk_client_next_effect(SkClient* c, SkEffect* out);
bool      sk_client_stats(const SkClient* c, SkClientStats* out);

#ifdef __cplusplus
}
#endif
