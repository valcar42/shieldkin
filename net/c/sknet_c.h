#pragma once
/* sknet_c: a C ABI over the C++ protocol (sk/net/Protocol.h) and transport (ENet), for the Rust
 * server (PLAN §6.34). Protocol.h stays the single source of truth: every encode/decode here runs
 * the C++ code, so the game client and the Rust server can't drift apart.
 *
 * Buffers: functions that encode write into (out, cap) and return the length, or 0 on failure
 * (invalid input or cap too small). Strings are NUL-terminated and truncated to the field size. */

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* ---- transport ---- */
typedef struct sk_host sk_host;

enum { SK_EVENT_NONE = 0, SK_EVENT_CONNECT = 1, SK_EVENT_DISCONNECT = 2, SK_EVENT_RECEIVE = 3, SK_EVENT_RAW = 4 };

typedef struct
{
	uint8_t        type;
	uint32_t       peer;
	const uint8_t* data; /* valid until the next sk_next_event / sk_service call */
	size_t         len;
	char           addr[64]; /* SK_EVENT_RAW: who sent the datagram */
	uint16_t       addr_port;
} sk_event;

sk_host* sk_listen(uint16_t port, size_t max_peers);
void     sk_free(sk_host* host);
/* Pumps the network for up to timeout_ms and queues the events; drain them with sk_next_event. */
void     sk_service(sk_host* host, uint32_t timeout_ms);
int      sk_next_event(sk_host* host, sk_event* out);
void     sk_send(sk_host* host, uint32_t peer, uint8_t channel, const uint8_t* data, size_t len);
void     sk_send_many(sk_host* host, const uint32_t* peers, size_t count, uint8_t channel, const uint8_t* data, size_t len);
void     sk_broadcast(sk_host* host, uint8_t channel, const uint8_t* data, size_t len, uint32_t except_peer);
void     sk_disconnect(sk_host* host, uint32_t peer);
void     sk_flush(sk_host* host);
uint32_t sk_rtt_ms(sk_host* host, uint32_t peer);
/* A plain datagram from the game socket (rendezvous traffic); answers arrive as SK_EVENT_RAW. */
void     sk_send_raw(sk_host* host, const char* addr, uint16_t port, const uint8_t* data, size_t len);

/* ---- constants ---- */
uint16_t    sk_protocol_version(void);
const char* sk_build_id(void);
int         sk_peek_type(const uint8_t* data, size_t len); /* message type, or -1 */
int         sk_is_net_id(uint32_t id);

/* ---- session ---- */
typedef struct
{
	uint16_t protocol;
	char     build[64];
	char     name[64];
	uint8_t  runtime;
	uint8_t  request_host;
	uint8_t  observer;
	uint64_t resume;
	char     password[128];
} sk_hello;

typedef struct
{
	uint16_t id;
	char     name[64];
	uint8_t  runtime;
} sk_peer;

int    sk_decode_hello(const uint8_t* data, size_t len, sk_hello* out);

/* ---- client side (headless bots, docs/design/bot-players.md Tier B): join and send poses like a game ---- */
sk_host* sk_connect(const char* addr, uint16_t port); /* a client host connecting to a server; NULL on failure */
size_t   sk_encode_hello(const sk_hello* hello, uint8_t* out, size_t cap); /* protocol and build: this build's when 0 / empty */
int      sk_decode_welcome_id(const uint8_t* data, size_t len, uint16_t* your_id);

typedef struct
{
	float x, y, z;    /* metres, relative to the root (hmd/hands) */
	float qx, qy, qz, qw;
} sk_xform;

typedef struct
{
	uint32_t tick;   /* 45 Hz ticks of the sender's clock (client/src/Net.cpp ClockTick) */
	uint32_t space;  /* worldspace (exterior) or cell (interior) form id */
	float    x, y, z; /* root, game units */
	float    yaw;    /* radians, as Actor::GetAngleZ */
	sk_xform hmd, left, right;
	uint8_t  fingers[10];
} sk_pose;

size_t sk_encode_pose(const sk_pose* pose, uint8_t* out, size_t cap); /* playerId 0: the server stamps the sender */
/* flags: bit 0 resumed, bit 1 the server runs quest scripts */
size_t sk_encode_welcome(uint16_t your_id, const sk_peer* peers, size_t count, uint64_t session, uint8_t resumed, uint8_t* out, size_t cap);
size_t sk_encode_reject(const char* reason, uint8_t* out, size_t cap);
size_t sk_encode_peer_joined(const sk_peer* peer, uint8_t* out, size_t cap);
size_t sk_encode_peer_left(const sk_peer* peer, uint8_t* out, size_t cap);
size_t sk_encode_host(uint16_t host_id, uint8_t* out, size_t cap);

/* ---- lobby: what a server browser sees (answer to a kInfoRequest, over ENet or a LAN datagram) ---- */
typedef struct
{
	char     name[128];
	char     campaign[128];
	uint16_t players;
	uint16_t max_players;
	uint8_t  password;
	uint16_t game_port;
} sk_server_info;

size_t   sk_encode_server_info(const sk_server_info* info, uint8_t* out, size_t cap);
uint16_t sk_lan_port(void);

/* ---- rendezvous (PLAN 6.31): datagrams prefixed with "SKRV" ---- */
typedef struct
{
	char     name[128];
	char     campaign[128];
	char     build[64];
	uint16_t protocol;
	uint16_t players;
	uint16_t max_players;
	uint8_t  password;
	uint16_t game_port;
	char     address[64]; /* public address and port to connect to */
	uint16_t port;
} sk_rv_server;

int    sk_peek_raw(const uint8_t* data, size_t len); /* rendezvous message type, or -1 */
uint16_t sk_rendezvous_port(void);
/* server side: register (this build) / read the answer */
size_t sk_encode_rv_register(const sk_server_info* info, uint8_t listed, const char* code, uint64_t token, uint8_t* out, size_t cap);
int    sk_decode_rv_registered(const uint8_t* data, size_t len, char code[16], uint64_t* token, char addr[64], uint16_t* port);
/* rendezvous side */
int    sk_decode_rv_register(const uint8_t* data, size_t len, sk_rv_server* info, uint8_t* listed, char code[16], uint64_t* token);
size_t sk_encode_rv_registered(const char* code, uint64_t token, const char* addr, uint16_t port, uint8_t* out, size_t cap);
int    sk_decode_rv_list_request(const uint8_t* data, size_t len, uint16_t* page);
size_t sk_encode_rv_list(uint16_t page, uint16_t pages, const sk_rv_server* servers, size_t count, uint8_t* out, size_t cap);
int    sk_decode_rv_resolve(const uint8_t* data, size_t len, char code[16]);
size_t sk_encode_rv_resolved(uint8_t found, const sk_rv_server* server, uint8_t* out, size_t cap);
/* hole punching: the rendezvous introduces a client to a server; both then punch towards each other */
size_t sk_encode_rv_introduce(const char* addr, uint16_t port, uint8_t* out, size_t cap);
int    sk_decode_rv_introduce(const uint8_t* data, size_t len, char addr[64], uint16_t* port);
size_t sk_encode_rv_punch(uint8_t* out, size_t cap);
/* relay (symmetric NAT): addresses are empty when they mean "the rendezvous's own host" */
int    sk_decode_rv_relay_request(const uint8_t* data, size_t len, char code[16]);
size_t sk_encode_rv_relayed(uint8_t ok, const char* addr, uint16_t port, const char* reason, uint8_t* out, size_t cap);
size_t sk_encode_rv_relay_open(const char* addr, uint16_t port, uint8_t* out, size_t cap);
int    sk_decode_rv_relay_open(const uint8_t* data, size_t len, char addr[64], uint16_t* port);

/* ---- poses: decode, stamp the sender's real id, re-encode ---- */
typedef struct
{
	uint32_t space;
	float    x, y, z;
} sk_pose_info;

size_t sk_pose_restamp(const uint8_t* data, size_t len, uint16_t player_id, sk_pose_info* info, uint8_t* out, size_t cap);

/* ---- NPC batches ---- */
typedef struct sk_batch sk_batch; /* a decoded batch */

typedef struct
{
	uint32_t form_id;
	float    x, y, z;
} sk_npc;

sk_batch* sk_batch_decode(const uint8_t* data, size_t len);
void      sk_batch_free(sk_batch* batch);
uint32_t  sk_batch_space(const sk_batch* batch);
size_t    sk_batch_count(const sk_batch* batch);
int       sk_batch_entry(const sk_batch* batch, size_t index, sk_npc* out);
/* Re-encodes only the entries at `indices` (same tick and space). */
size_t    sk_batch_encode_subset(const sk_batch* batch, const uint32_t* indices, size_t count, uint8_t* out, size_t cap);
/* An entry's NpcFlags (sk::net::kNpcDead ...), and clearing some of them before a re-encode (the relay's death guard). */
uint8_t   sk_batch_flags(const sk_batch* batch, size_t index);
void      sk_batch_clear_flags(sk_batch* batch, size_t index, uint8_t mask);
size_t    sk_encode_npc_owned(const uint32_t* form_ids, size_t count, uint8_t* out, size_t cap);

/* ---- world: spawns, story, mod events ---- */
int    sk_decode_spawn(const uint8_t* data, size_t len, uint32_t* net_id);
int    sk_decode_despawn(const uint8_t* data, size_t len, uint32_t* net_id);
int    sk_decode_quest_stage(const uint8_t* data, size_t len, uint32_t* quest, uint16_t* stage, uint32_t* seq);
size_t sk_encode_quest_stage(uint32_t quest, uint16_t stage, uint32_t seq, uint8_t* out, size_t cap);
/* Decodes a mod event, stamps the real sender, re-encodes; *target receives its target (0xFFFF = all). */
size_t sk_modevent_restamp(const uint8_t* data, size_t len, uint16_t sender, uint16_t* target, uint8_t* out, size_t cap);

/* ---- engine commands (server-run quests, PLAN M1) ---- */
typedef struct sk_cmd_arg {
	uint8_t     kind;  /* 0 none, 1 int, 2 float, 3 bool, 4 string, 5 form */
	int32_t     i;     /* int, bool */
	float       f;
	uint32_t    form;
	const char* str;   /* string: the text; form: its Papyrus type */
} sk_cmd_arg;
size_t sk_encode_engine_cmd(uint32_t seq, uint32_t quest, const char* native_name, uint32_t target, int32_t alias, const sk_cmd_arg* args, size_t count,
	uint8_t* out, size_t cap);

/* ---- appearance: decodes, stamps the sender, re-encodes (0 if it isn't one) ---- */
size_t sk_appearance_restamp(const uint8_t* data, size_t len, uint16_t sender, uint8_t* out, size_t cap);

/* ---- story choices the party votes on: each option's (quest, stage, fragment function) ---- */
size_t sk_encode_decisions(const uint32_t* quests, const uint16_t* stages, const char* const* functions, size_t count, uint8_t* out, size_t cap);

/* ---- the server's load order (cross-play form id mapping) ---- */
size_t sk_encode_load_order(const char* const* plugins, size_t count, uint8_t* out, size_t cap);

/* ---- party votes (PLAN M1 criterion 10) ---- */
typedef struct sk_vote_proposal {
	char    question[256];
	char    options[16][128];
	uint8_t count;
	uint8_t long_vote;
} sk_vote_proposal;
int    sk_decode_vote_open(const uint8_t* data, size_t len, sk_vote_proposal* out);
size_t sk_encode_vote_open(uint32_t id, const char* question, const char* const* options, size_t count, const uint8_t* candidates,
	size_t ncandidates, float seconds, int tiebreak, uint8_t* out, size_t cap);
int    sk_decode_vote_ballot(const uint8_t* data, size_t len, uint32_t* id, uint8_t ranking[16], uint8_t* count, uint8_t* locked);
size_t sk_encode_vote_status(uint32_t id, float seconds, const uint16_t* locked, size_t nlocked, uint16_t voters, uint8_t* out, size_t cap);
size_t sk_encode_vote_result(uint32_t id, uint8_t option, int by_dice, const char* summary, uint8_t* out, size_t cap);

/* ---- world state (divergence detection): references the story touched; each game's report of its world ---- */
typedef struct sk_world sk_world; /* a decoded kWorldState */

typedef struct
{
	uint32_t seq;
	uint32_t space;
	uint8_t  controls; /* WorldState::Controls bits */
	uint8_t  essential;
	float    health;
	size_t   refs;
	size_t   quests;
} sk_world_info;

typedef struct
{
	uint32_t form;
	uint8_t  flags; /* WorldRef::Flag bits */
	uint8_t  open;
	uint32_t pose;
	uint32_t furniture;
	float    x, y, z; /* game units (quantised to kWorldStep) */
	char     name[64];
} sk_world_ref;

size_t    sk_encode_world_watch(const uint32_t* refs, size_t count, uint8_t* out, size_t cap);
sk_world* sk_world_decode(const uint8_t* data, size_t len);
void      sk_world_free(sk_world* world);
void      sk_world_get_info(const sk_world* world, sk_world_info* out);
int       sk_world_ref_at(const sk_world* world, size_t index, sk_world_ref* out);
int       sk_world_quest_at(const sk_world* world, size_t index, uint32_t* quest, uint16_t* stage);
/* (tests: a game's report, from the same fields) */
size_t    sk_encode_world_state(const sk_world_info* info, const sk_world_ref* refs, const uint32_t* quests, const uint16_t* stages, uint8_t* out,
	size_t cap);

#ifdef __cplusplus
}
#endif
