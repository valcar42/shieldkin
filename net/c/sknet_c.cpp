#include <cstdio>
#include "sknet_c.h"

#include "sk/net/Transport.h"

#include <cstring>
#include <deque>

using namespace sk::net;

struct sk_host
{
	std::unique_ptr<Host> host;
	struct Pending
	{
		std::uint8_t              type;
		std::uint32_t             peer;
		std::vector<std::uint8_t> data;
		std::string               addr{};
		std::uint16_t             port{ 0 };
	};
	std::deque<Pending>       queue;
	std::vector<std::uint8_t> current;  // backs the last event handed out
};

struct sk_batch
{
	NpcBatch batch;
};

struct sk_world
{
	WorldState state;
};

namespace
{
	std::size_t Out(const std::vector<std::uint8_t>& a_bytes, std::uint8_t* a_out, std::size_t a_cap)
	{
		if (a_bytes.size() > a_cap) {
			return 0;
		}
		std::memcpy(a_out, a_bytes.data(), a_bytes.size());
		return a_bytes.size();
	}

	template <std::size_t N>
	void Copy(char (&a_dst)[N], const std::string& a_src)
	{
		const std::size_t n = a_src.size() < N - 1 ? a_src.size() : N - 1;
		std::memcpy(a_dst, a_src.data(), n);
		a_dst[n] = '\0';
	}

	PeerInfo ToInfo(const sk_peer* a_p) { return { a_p->id, a_p->name, static_cast<Runtime>(a_p->runtime) }; }

	// The C++ decoders trust their caller to have checked the type header; across the C ABI we
	// check it ourselves, so handing the wrong message to a decoder fails instead of misparsing.
	bool Is(const std::uint8_t* a_d, std::size_t a_n, MsgType a_t)
	{
		auto t = PeekType(a_d, a_n);
		return t && *t == a_t;
	}
}

extern "C" {

sk_host* sk_listen(uint16_t port, size_t max_peers)
{
	auto h = Host::Listen(port, max_peers);
	if (!h) {
		return nullptr;
	}
	auto* out = new sk_host;
	out->host = std::move(h);
	return out;
}

void sk_free(sk_host* host) { delete host; }

void sk_service(sk_host* host, uint32_t timeout_ms)
{
	TransportCallbacks cb;
	cb.onConnect = [host](PeerHandle p) { host->queue.push_back({ SK_EVENT_CONNECT, p, {} }); };
	cb.onDisconnect = [host](PeerHandle p) { host->queue.push_back({ SK_EVENT_DISCONNECT, p, {} }); };
	cb.onReceive = [host](PeerHandle p, const std::uint8_t* d, std::size_t n) {
		host->queue.push_back({ SK_EVENT_RECEIVE, p, std::vector<std::uint8_t>(d, d + n) });
	};
	cb.onRaw = [host](const std::string& a, std::uint16_t port, const std::uint8_t* d, std::size_t n) {
		host->queue.push_back({ SK_EVENT_RAW, 0, std::vector<std::uint8_t>(d, d + n), a, port });
	};
	host->host->Service(cb, timeout_ms);
}

int sk_next_event(sk_host* host, sk_event* out)
{
	if (host->queue.empty()) {
		return 0;
	}
	auto& e = host->queue.front();
	host->current = std::move(e.data);
	*out = {};
	out->type = e.type;
	out->peer = e.peer;
	out->data = host->current.data();
	out->len = host->current.size();
	Copy(out->addr, e.addr);
	out->addr_port = e.port;
	host->queue.pop_front();
	return 1;
}

void sk_send(sk_host* host, uint32_t peer, uint8_t channel, const uint8_t* data, size_t len)
{
	host->host->Send(peer, static_cast<Channel>(channel), std::vector<std::uint8_t>(data, data + len));
}

void sk_send_many(sk_host* host, const uint32_t* peers, size_t count, uint8_t channel, const uint8_t* data, size_t len)
{
	host->host->SendMany(peers, count, static_cast<Channel>(channel), std::vector<std::uint8_t>(data, data + len));
}

void sk_broadcast(sk_host* host, uint8_t channel, const uint8_t* data, size_t len, uint32_t except_peer)
{
	host->host->Broadcast(static_cast<Channel>(channel), std::vector<std::uint8_t>(data, data + len), except_peer);
}

void     sk_disconnect(sk_host* host, uint32_t peer) { host->host->Disconnect(peer); }
void     sk_flush(sk_host* host) { host->host->Flush(); }
uint32_t sk_rtt_ms(sk_host* host, uint32_t peer) { return host->host->RoundTripMs(peer); }

void sk_send_raw(sk_host* host, const char* addr, uint16_t port, const uint8_t* data, size_t len)
{
	host->host->SendRaw(addr, port, std::vector<std::uint8_t>(data, data + len));
}

uint16_t    sk_protocol_version(void) { return kProtocolVersion; }
const char* sk_build_id(void) { return SK_BUILD_ID; }
int         sk_is_net_id(uint32_t id) { return IsNetId(id) ? 1 : 0; }

int sk_peek_type(const uint8_t* data, size_t len)
{
	auto t = PeekType(data, len);
	return t ? static_cast<int>(*t) : -1;
}

int sk_decode_hello(const uint8_t* data, size_t len, sk_hello* out)
{
	if (!Is(data, len, MsgType::kHello)) return 0;
	auto h = DecodeHello(data, len);
	if (!h) {
		return 0;
	}
	*out = {};
	out->protocol = h->protocol;
	Copy(out->build, h->build);
	Copy(out->name, h->name);
	out->runtime = static_cast<uint8_t>(h->runtime);
	out->request_host = h->requestHost;
	out->observer = h->observer;
	out->resume = h->resume;
	Copy(out->password, h->password);
	return 1;
}

sk_host* sk_connect(const char* addr, uint16_t port)
{
	auto h = Host::Connect(addr, port);
	if (!h) {
		return nullptr;
	}
	auto* out = new sk_host;
	out->host = std::move(h);
	return out;
}

size_t sk_encode_hello(const sk_hello* hello, uint8_t* out, size_t cap)
{
	Hello h;
	h.protocol = hello->protocol ? hello->protocol : kProtocolVersion;
	h.build = hello->build[0] ? std::string(hello->build) : std::string(SK_BUILD_ID);
	h.name = hello->name;
	h.runtime = static_cast<Runtime>(hello->runtime);
	h.requestHost = hello->request_host != 0;
	h.observer = hello->observer != 0;
	h.resume = hello->resume;
	h.password = hello->password;
	return Out(Encode(h), out, cap);
}

int sk_decode_welcome_id(const uint8_t* data, size_t len, uint16_t* your_id)
{
	if (!Is(data, len, MsgType::kWelcome)) return 0;
	auto w = DecodeWelcome(data, len);
	if (!w) {
		return 0;
	}
	*your_id = w->yourId;
	return 1;
}

size_t sk_encode_pose(const sk_pose* pose, uint8_t* out, size_t cap)
{
	const auto xf = [](const sk_xform& a) { return Transform{ { a.x, a.y, a.z }, { a.qx, a.qy, a.qz, a.qw } }; };
	Pose p;
	p.tick = pose->tick;
	p.space = pose->space;
	p.rootPos = { pose->x, pose->y, pose->z };
	p.rootYaw = pose->yaw;
	p.hmd = xf(pose->hmd);
	p.left = xf(pose->left);
	p.right = xf(pose->right);
	std::memcpy(p.fingers.data(), pose->fingers, p.fingers.size());
	return Out(Encode(p), out, cap);
}

size_t sk_encode_server_info(const sk_server_info* info, uint8_t* out, size_t cap)
{
	ServerInfo i{ kProtocolVersion, SK_BUILD_ID, info->name, info->campaign, info->players, info->max_players, info->password != 0, info->game_port };
	return Out(Encode(i), out, cap);
}

uint16_t sk_lan_port(void) { return kLanPort; }

namespace
{
	RvServer FromC(const sk_rv_server& a_s)
	{
		return { ServerInfo{ a_s.protocol, a_s.build, a_s.name, a_s.campaign, a_s.players, a_s.max_players, a_s.password != 0, a_s.game_port },
			a_s.address, a_s.port };
	}

	void ToC(const ServerInfo& a_i, sk_rv_server& a_out)
	{
		Copy(a_out.name, a_i.name);
		Copy(a_out.campaign, a_i.campaign);
		Copy(a_out.build, a_i.build);
		a_out.protocol = a_i.protocol;
		a_out.players = a_i.players;
		a_out.max_players = a_i.maxPlayers;
		a_out.password = a_i.password;
		a_out.game_port = a_i.gamePort;
	}

	void CopyCode(char (&a_dst)[16], const std::string& a_src) { Copy(a_dst, a_src); }
}

int sk_peek_raw(const uint8_t* data, size_t len)
{
	auto t = PeekRaw(data, len);
	return t ? static_cast<int>(*t) : -1;
}

uint16_t sk_rendezvous_port(void) { return kRendezvousPort; }

size_t sk_encode_rv_register(const sk_server_info* info, uint8_t listed, const char* code, uint64_t token, uint8_t* out, size_t cap)
{
	RvRegister r{ ServerInfo{ kProtocolVersion, SK_BUILD_ID, info->name, info->campaign, info->players, info->max_players, info->password != 0, info->game_port },
		listed != 0, code ? code : "", token };
	return Out(Encode(r), out, cap);
}

int sk_decode_rv_registered(const uint8_t* data, size_t len, char code[16], uint64_t* token, char addr[64], uint16_t* port)
{
	auto r = DecodeRvRegistered(data, len);
	if (!r) return 0;
	CopyCode(*reinterpret_cast<char(*)[16]>(code), r->code);
	Copy(*reinterpret_cast<char(*)[64]>(addr), r->publicAddress);
	*token = r->token;
	*port = r->publicPort;
	return 1;
}

int sk_decode_rv_register(const uint8_t* data, size_t len, sk_rv_server* info, uint8_t* listed, char code[16], uint64_t* token)
{
	auto r = DecodeRvRegister(data, len);
	if (!r) return 0;
	*info = {};
	ToC(r->info, *info);
	*listed = r->listed;
	CopyCode(*reinterpret_cast<char(*)[16]>(code), r->code);
	*token = r->token;
	return 1;
}

size_t sk_encode_rv_registered(const char* code, uint64_t token, const char* addr, uint16_t port, uint8_t* out, size_t cap)
{
	return Out(Encode(RvRegistered{ code, token, addr, port }), out, cap);
}

int sk_decode_rv_list_request(const uint8_t* data, size_t len, uint16_t* page)
{
	auto p = DecodeRvListRequest(data, len);
	if (!p) return 0;
	*page = *p;
	return 1;
}

size_t sk_encode_rv_list(uint16_t page, uint16_t pages, const sk_rv_server* servers, size_t count, uint8_t* out, size_t cap)
{
	RvList l{ page, pages, {} };
	for (size_t i = 0; i < count; ++i) {
		l.servers.push_back(FromC(servers[i]));
	}
	return Out(Encode(l), out, cap);
}

int sk_decode_rv_resolve(const uint8_t* data, size_t len, char code[16])
{
	auto c = DecodeRvResolve(data, len);
	if (!c) return 0;
	CopyCode(*reinterpret_cast<char(*)[16]>(code), *c);
	return 1;
}

size_t sk_encode_rv_introduce(const char* addr, uint16_t port, uint8_t* out, size_t cap) { return Out(Encode(RvIntroduce{ addr, port }), out, cap); }
size_t sk_encode_rv_punch(uint8_t* out, size_t cap) { return Out(EncodeRvPunch(), out, cap); }

int sk_decode_rv_relay_request(const uint8_t* data, size_t len, char code[16])
{
	auto c = DecodeRvRelayRequest(data, len);
	if (!c) return 0;
	Copy(*reinterpret_cast<char(*)[16]>(code), *c);
	return 1;
}

size_t sk_encode_rv_relayed(uint8_t ok, const char* addr, uint16_t port, const char* reason, uint8_t* out, size_t cap)
{
	return Out(Encode(RvRelayed{ ok != 0, addr, port, reason }), out, cap);
}

size_t sk_encode_rv_relay_open(const char* addr, uint16_t port, uint8_t* out, size_t cap) { return Out(Encode(RvRelayOpen{ addr, port }), out, cap); }

int sk_decode_rv_relay_open(const uint8_t* data, size_t len, char addr[64], uint16_t* port)
{
	auto o = DecodeRvRelayOpen(data, len);
	if (!o) return 0;
	Copy(*reinterpret_cast<char(*)[64]>(addr), o->address);
	*port = o->port;
	return 1;
}

int sk_decode_rv_introduce(const uint8_t* data, size_t len, char addr[64], uint16_t* port)
{
	auto i = DecodeRvIntroduce(data, len);
	if (!i) return 0;
	Copy(*reinterpret_cast<char(*)[64]>(addr), i->address);
	*port = i->port;
	return 1;
}

size_t sk_encode_rv_resolved(uint8_t found, const sk_rv_server* server, uint8_t* out, size_t cap)
{
	RvResolved r{ found != 0, found && server ? FromC(*server) : RvServer{} };
	return Out(Encode(r), out, cap);
}

size_t sk_encode_welcome(uint16_t your_id, const sk_peer* peers, size_t count, uint64_t session, uint8_t resumed, uint8_t* out, size_t cap)
{
	Welcome w{ your_id, {}, session, (resumed & 1) != 0, (resumed & 2) != 0 };  // resumed: bit 0 resumed, bit 1 the server runs quests
	for (size_t i = 0; i < count; ++i) {
		w.peers.push_back(ToInfo(&peers[i]));
	}
	return Out(Encode(w), out, cap);
}

size_t sk_encode_reject(const char* reason, uint8_t* out, size_t cap) { return Out(Encode(Reject{ reason }), out, cap); }
size_t sk_encode_peer_joined(const sk_peer* peer, uint8_t* out, size_t cap) { return Out(Encode(MsgType::kPeerJoined, ToInfo(peer)), out, cap); }
size_t sk_encode_peer_left(const sk_peer* peer, uint8_t* out, size_t cap) { return Out(Encode(MsgType::kPeerLeft, ToInfo(peer)), out, cap); }
size_t sk_encode_host(uint16_t host_id, uint8_t* out, size_t cap) { return Out(Encode(HostInfo{ host_id }), out, cap); }

size_t sk_pose_restamp(const uint8_t* data, size_t len, uint16_t player_id, sk_pose_info* info, uint8_t* out, size_t cap)
{
	if (!Is(data, len, MsgType::kPose)) return 0;
	auto pose = DecodePose(data, len);
	if (!pose) {
		return 0;
	}
	pose->playerId = player_id;  // never trust the client's claimed id
	*info = { pose->space, pose->rootPos.x, pose->rootPos.y, pose->rootPos.z };
	return Out(Encode(*pose), out, cap);
}

sk_batch* sk_batch_decode(const uint8_t* data, size_t len)
{
	if (!Is(data, len, MsgType::kNpcBatch)) return nullptr;
	auto b = DecodeNpcBatch(data, len);
	return b ? new sk_batch{ std::move(*b) } : nullptr;
}

void     sk_batch_free(sk_batch* batch) { delete batch; }
uint32_t sk_batch_space(const sk_batch* batch) { return batch->batch.space; }
size_t   sk_batch_count(const sk_batch* batch) { return batch->batch.npcs.size(); }

int sk_batch_entry(const sk_batch* batch, size_t index, sk_npc* out)
{
	if (index >= batch->batch.npcs.size()) {
		return 0;
	}
	const auto& e = batch->batch.npcs[index];
	*out = { e.formId, e.pos.x, e.pos.y, e.pos.z };
	return 1;
}

size_t sk_batch_encode_subset(const sk_batch* batch, const uint32_t* indices, size_t count, uint8_t* out, size_t cap)
{
	NpcBatch sub{ batch->batch.tick, batch->batch.space, {} };
	for (size_t i = 0; i < count; ++i) {
		if (indices[i] < batch->batch.npcs.size()) {
			sub.npcs.push_back(batch->batch.npcs[indices[i]]);
		}
	}
	return Out(Encode(sub), out, cap);
}

uint8_t sk_batch_flags(const sk_batch* batch, size_t index)
{
	return index < batch->batch.npcs.size() ? batch->batch.npcs[index].flags : 0;
}

void sk_batch_clear_flags(sk_batch* batch, size_t index, uint8_t mask)
{
	if (index < batch->batch.npcs.size()) {
		batch->batch.npcs[index].flags &= static_cast<std::uint8_t>(~mask);
	}
}

size_t sk_encode_npc_owned(const uint32_t* form_ids, size_t count, uint8_t* out, size_t cap)
{
	return Out(Encode(NpcOwned{ std::vector<std::uint32_t>(form_ids, form_ids + count) }), out, cap);
}

int sk_decode_spawn(const uint8_t* data, size_t len, uint32_t* net_id)
{
	if (!Is(data, len, MsgType::kSpawn)) return 0;
	auto s = DecodeSpawn(data, len);
	if (!s) return 0;
	*net_id = s->netId;
	return 1;
}

int sk_decode_despawn(const uint8_t* data, size_t len, uint32_t* net_id)
{
	if (!Is(data, len, MsgType::kDespawn)) return 0;
	auto d = DecodeDespawn(data, len);
	if (!d) return 0;
	*net_id = d->netId;
	return 1;
}

int sk_decode_quest_stage(const uint8_t* data, size_t len, uint32_t* quest, uint16_t* stage, uint32_t* seq)
{
	if (!Is(data, len, MsgType::kQuestStage)) return 0;
	auto q = DecodeQuestStage(data, len);
	if (!q) return 0;
	*quest = q->quest, *stage = q->stage, *seq = q->seq;
	return 1;
}

size_t sk_encode_quest_stage(uint32_t quest, uint16_t stage, uint32_t seq, uint8_t* out, size_t cap)
{
	return Out(Encode(QuestStage{ quest, stage, seq }), out, cap);
}

size_t sk_modevent_restamp(const uint8_t* data, size_t len, uint16_t sender, uint16_t* target, uint8_t* out, size_t cap)
{
	if (!Is(data, len, MsgType::kModEvent)) return 0;
	auto e = DecodeModEvent(data, len);
	if (!e) return 0;
	e->sender = sender;
	*target = e->target;
	return Out(Encode(*e), out, cap);
}


size_t sk_encode_engine_cmd(uint32_t seq, uint32_t quest, const char* native_name, uint32_t target, int32_t alias, const sk_cmd_arg* args,
	size_t count, uint8_t* out, size_t cap)
{
	EngineCmd m{ seq, quest, native_name ? native_name : "", target, static_cast<std::int16_t>(alias), {} };
	for (size_t k = 0; k < count; ++k) {
		CmdArg a;
		a.kind = static_cast<CmdArg::Kind>(args[k].kind);
		a.i = args[k].i, a.f = args[k].f, a.form = args[k].form;
		a.str = args[k].str ? args[k].str : "";
		m.args.push_back(std::move(a));
	}
	return Out(Encode(m), out, cap);
}

size_t sk_appearance_restamp(const uint8_t* data, size_t len, uint16_t sender, uint8_t* out, size_t cap)
{
	if (!Is(data, len, MsgType::kAppearance)) return 0;
	auto a = DecodeAppearance(data, len);
	if (!a) return 0;
	a->player = sender;
	return Out(Encode(*a), out, cap);
}

size_t sk_encode_decisions(const uint32_t* quests, const uint16_t* stages, const char* const* functions, size_t count, uint8_t* out, size_t cap)
{
	Decisions m;
	for (size_t k = 0; k < count; ++k) m.fragments.push_back({ quests[k], stages[k], functions[k] ? functions[k] : "" });
	return Out(Encode(m), out, cap);
}

size_t sk_encode_load_order(const char* const* plugins, size_t count, uint8_t* out, size_t cap)
{
	LoadOrder m;
	for (size_t k = 0; k < count; ++k) m.plugins.emplace_back(plugins[k] ? plugins[k] : "");
	return Out(Encode(m), out, cap);
}

int sk_decode_vote_open(const uint8_t* data, size_t len, sk_vote_proposal* out)
{
	if (!Is(data, len, MsgType::kVoteOpen)) return 0;
	auto v = DecodeVoteOpen(data, len);
	if (!v) return 0;
	*out = {};
	std::snprintf(out->question, sizeof out->question, "%s", v->question.c_str());
	out->count = static_cast<uint8_t>(std::min<size_t>(v->options.size(), 16));
	for (size_t k = 0; k < out->count; ++k) {
		std::snprintf(out->options[k], sizeof out->options[k], "%s", v->options[k].c_str());
	}
	out->long_vote = v->longVote;
	return 1;
}

size_t sk_encode_vote_open(uint32_t id, const char* question, const char* const* options, size_t count, const uint8_t* candidates,
	size_t ncandidates, float seconds, int tiebreak, uint8_t* out, size_t cap)
{
	VoteOpen m{ id, question ? question : "", {}, {}, seconds, tiebreak != 0, false };
	for (size_t k = 0; k < count; ++k) m.options.emplace_back(options[k] ? options[k] : "");
	m.candidates.assign(candidates, candidates + ncandidates);
	return Out(Encode(m), out, cap);
}

int sk_decode_vote_ballot(const uint8_t* data, size_t len, uint32_t* id, uint8_t ranking[16], uint8_t* count, uint8_t* locked)
{
	if (!Is(data, len, MsgType::kVoteBallot)) return 0;
	auto b = DecodeVoteBallot(data, len);
	if (!b) return 0;
	*id = b->id;
	*count = static_cast<uint8_t>(std::min<size_t>(b->ranking.size(), 16));
	std::copy_n(b->ranking.begin(), *count, ranking);
	*locked = b->locked;
	return 1;
}

size_t sk_encode_vote_status(uint32_t id, float seconds, const uint16_t* locked, size_t nlocked, uint16_t voters, uint8_t* out, size_t cap)
{
	return Out(Encode(VoteStatus{ id, seconds, std::vector<std::uint16_t>(locked, locked + nlocked), voters }), out, cap);
}

size_t sk_encode_vote_result(uint32_t id, uint8_t option, int by_dice, const char* summary, uint8_t* out, size_t cap)
{
	return Out(Encode(VoteResult{ id, option, by_dice != 0, summary ? summary : "" }), out, cap);
}

size_t sk_encode_world_watch(const uint32_t* refs, size_t count, uint8_t* out, size_t cap)
{
	return Out(Encode(WorldWatch{ std::vector<std::uint32_t>(refs, refs + count) }), out, cap);
}

sk_world* sk_world_decode(const uint8_t* data, size_t len)
{
	if (!Is(data, len, MsgType::kWorldState)) return nullptr;
	auto w = DecodeWorldState(data, len);
	return w ? new sk_world{ std::move(*w) } : nullptr;
}

void sk_world_free(sk_world* world) { delete world; }

void sk_world_get_info(const sk_world* world, sk_world_info* out)
{
	const auto& s = world->state;
	*out = { s.seq, s.space, s.controls, static_cast<uint8_t>(s.essential), s.health, s.refs.size(), s.quests.size() };
}

int sk_world_ref_at(const sk_world* world, size_t index, sk_world_ref* out)
{
	if (index >= world->state.refs.size()) {
		return 0;
	}
	const auto& r = world->state.refs[index];
	*out = { r.form, r.flags, r.open, r.pose, r.furniture, r.pos[0] * kWorldStep, r.pos[1] * kWorldStep, r.pos[2] * kWorldStep, {} };
	Copy(out->name, r.name);
	return 1;
}

int sk_world_quest_at(const sk_world* world, size_t index, uint32_t* quest, uint16_t* stage)
{
	if (index >= world->state.quests.size()) {
		return 0;
	}
	*quest = world->state.quests[index].first, *stage = world->state.quests[index].second;
	return 1;
}

size_t sk_encode_world_state(const sk_world_info* info, const sk_world_ref* refs, const uint32_t* quests, const uint16_t* stages, uint8_t* out, size_t cap)
{
	WorldState m{ info->seq, info->space, {}, {}, info->controls, info->essential != 0, info->health };
	for (size_t k = 0; k < info->refs; ++k) {
		const auto& r = refs[k];
		m.refs.push_back({ r.form, r.flags, r.open, r.pose, r.furniture, { PackWorld(r.x), PackWorld(r.y), PackWorld(r.z) }, r.name });
	}
	for (size_t k = 0; k < info->quests; ++k) m.quests.emplace_back(quests[k], stages[k]);
	return Out(Encode(m), out, cap);
}

}  // extern "C"
