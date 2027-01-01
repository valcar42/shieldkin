// The body view of sk-sim (server-rs/sk-sim/src/bodies.rs, C ABI in ffi.rs): the server's ragdolls and moving items as
// this game shows them. Feed it the `shieldkin.body` ModEvents; ask it for each body's pose now (interpolated on the
// server's tick timeline). Same library as sk_sim.h; plain C.
#pragma once
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct SkBodyView SkBodyView;

typedef struct SkBodyInfo
{
	uint32_t entity;  // the server's entity id
	uint8_t  kind;    // 1 ragdoll, 2 loose item
	uint32_t form;    // the server's form (map with quests::ToLocal)
	uint32_t skel;    // the skeleton (bone names: sk_body_view_name)
	uint8_t  flags;   // 1 at rest, 2 knocked down (it gets up when it rests), 4 recovering (round 25: drawn over the animation)
	uint32_t nodes;
} SkBodyInfo;

typedef struct SkNode
{
	float pos[3];  // game units, world
	float rot[4];  // x, y, z, w
} SkNode;

typedef struct SkBodyStats
{
	uint64_t frames, rests, syncs, ends, stale, bad;
} SkBodyStats;

SkBodyView* sk_body_view_new(void);
void        sk_body_view_free(SkBodyView* v);
void        sk_body_view_on_event(SkBodyView* v, const char* name, const char* payload, double now_s);
void        sk_body_view_on_message(SkBodyView* v, const uint8_t* msg, size_t len, double now_s);  // a whole kBody message
size_t      sk_body_view_count(const SkBodyView* v);
bool        sk_body_view_info(const SkBodyView* v, size_t i, SkBodyInfo* out);
size_t      sk_body_view_sample(const SkBodyView* v, uint32_t entity, double now_s, SkNode* out, size_t cap);  // nodes written
size_t      sk_body_view_name(const SkBodyView* v, uint32_t skel, size_t bone, char* out, size_t cap);    // NUL-terminated; 0 unknown
bool        sk_body_view_stats(const SkBodyView* v, SkBodyStats* out);
// the sync report's clock: the server tick shown for now_s (-1 none), the body's first tick and its end's tick (0 none)
bool        sk_body_view_ticks(const SkBodyView* v, uint32_t entity, double now_s, double* out_render, uint64_t* out_first, uint64_t* out_end);
// the server tick a body's get-up ends at (its last `end`'s get-up field; 0 none): the hand-back hold's end
uint64_t    sk_body_view_getup_end(const SkBodyView* v, uint32_t entity);
// (round 35) the server's get-up side from the body's last `end`: 1 the clip from his back, 0 from his front, -1 not sent
int32_t     sk_body_view_getup_side(const SkBodyView* v, uint32_t entity);
// a recovering body's hand-back tick (F_RECOVER, flags bit 2; 0: not recovering): KnockHoldRules.h RecoverWeight (round 25)
uint64_t    sk_body_view_recover_until(const SkBodyView* v, uint32_t entity);

#ifdef __cplusplus
}
#endif
