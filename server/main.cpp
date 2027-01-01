// FROZEN (2026-10-23): the Rust server (server-rs/) is the server now; it passes every suite and the
// real-game e2e. This file stays only as the reference the Rust port was checked against
// (SK_SERVER=cpp) until it's deleted after a short soak. New server features go into server-rs/ only.
// shieldkin-server: session + relay server (Drop-In host or dedicated). Runs on Linux/macOS/Windows.
//   shieldkin-server [--port 7777] [--max 8] [--any-build] [--aoi <units>] [--allow-observers]
//                    [--name <server name>] [--password <pw>] [--campaign <dir>] [--exit-when-empty <s>] [--no-lan]
//                    [--rendezvous <host[:port]>] [--public]
// Lobby: browsers query it before joining (kInfoRequest, or a LAN datagram on the discovery port). A campaign
// directory holds the campaign's name and its quest ledger; restarting on it restores the story.
// With --rendezvous the server registers from its game port (so the rendezvous sees its public
// address), gets an invite code, and with --public appears in the public server list.
// Interest: poses and NPC entries go only to players in the same space (worldspace or interior
// cell) and, with --aoi, within that radius.

#include "sk/net/Transport.h"

#include <algorithm>
#include <cctype>
#include <chrono>
#include <random>
#include <csignal>
#include <cstdio>
#include <cstring>
#include <ctime>
#include <filesystem>
#include <map>
#include <string>

using namespace sk::net;

#ifndef SK_BUILD_ID
#	define SK_BUILD_ID "dev"
#endif

namespace
{
	volatile std::sig_atomic_t g_stop = 0;

	struct Player
	{
		PeerInfo      info;
		bool          joined{ false };
		bool          requestHost{ false };
		std::uint64_t joinOrder{ 0 };
		std::uint32_t space{ 0 };  // last reported space (0 = unknown: no interest filter applied)
		bool          observer{ false };  // dev tool granted --allow-observers: sees everything
		Vec3          pos;
		// Connection health (real-world conditions): a lagging game loses its NPCs to a healthy one;
		// a game lagging for over a second can't stay world host. Recovery needs 2 s of good health.
		std::chrono::steady_clock::time_point lastHeard{ std::chrono::steady_clock::now() };
		std::chrono::steady_clock::time_point lagSince{}, healthySince{};
		bool                                  lagging{ false };
		std::uint64_t                         session{ 0 };  // resume token (graceful reconnects)
		bool                                  bye{ false };  // said goodbye: leaving on purpose, no grace period
	};

	// Interest: same space, and (if a radius is set) within it. Unknown spaces are let through so
	// clients that haven't reported yet still see the world.
	bool Interested(const Player& a_rx, std::uint32_t a_space, const Vec3& a_pos, float a_aoi)
	{
		if (a_rx.observer || a_rx.space == 0 || a_space == 0) {
			return true;
		}
		if (a_rx.space != a_space) {
			return false;
		}
		const float dx = a_rx.pos.x - a_pos.x, dy = a_rx.pos.y - a_pos.y;
		return a_aoi <= 0.0f || dx * dx + dy * dy <= a_aoi * a_aoi;
	}

	// Per-NPC authority (the model's decision): exactly one owner per actor at any time.
	struct NpcOwner
	{
		std::uint16_t                         owner{ 0 };
		std::chrono::steady_clock::time_point lastReport;
	};
	constexpr auto kOwnerStale = std::chrono::milliseconds(1000);  // owner stopped simulating it

	const char* RuntimeName(Runtime r)
	{
		switch (r) {
		case Runtime::kVR:  return "VR";
		case Runtime::kSE:  return "SE";
		case Runtime::kAE:  return "AE";
		case Runtime::kBot: return "bot";
		}
		return "?";
	}
}

int main(int argc, char** argv)
{
	std::uint16_t port = 7777;
	std::size_t   maxPeers = 8;
	bool          anyBuild = false;
	float         aoi = 0.0f;  // interest radius in units; 0 = whole space
	bool          allowObservers = false;  // dev relays only: never on a public server (it is a wallhack)
	std::string   ledgerPath;              // append-only quest ledger (campaign persistence)
	std::string   catalogPath;             // quest catalogue (tools/re/quest_catalog.py --server), generated from the game files
	int           lagRttMs = 300;          // --lag-rtt: round trip above this = lagging
	int           lagSilentMs = 400;       // --lag-silent: no packets for this long = lagging
	int           graceSeconds = 120;      // --grace: a dropped player's character waits this long for them to return
	std::string   serverName = "Shield-Kin server";
	std::string   password;                // --password: required in every Hello
	std::string   campaignDir;             // --campaign: name + ledger live here (resume a campaign by restarting on it)
	int           exitWhenEmpty = 0;       // --exit-when-empty: a hosted server shuts down this long after the last player
	bool          lan = true;              // answer LAN discovery (kLanPort)
	std::string   rvHost;                  // --rendezvous: register here for an invite code (and the list)
	std::uint16_t rvPort = kRendezvousPort;
	bool          listed = false;          // --public: appear in the public server list
	for (int i = 1; i < argc; ++i) {
		if (!std::strcmp(argv[i], "--port") && i + 1 < argc) {
			port = static_cast<std::uint16_t>(std::atoi(argv[++i]));
		} else if (!std::strcmp(argv[i], "--max") && i + 1 < argc) {
			maxPeers = static_cast<std::size_t>(std::atoi(argv[++i]));
		} else if (!std::strcmp(argv[i], "--aoi") && i + 1 < argc) {
			aoi = static_cast<float>(std::atof(argv[++i]));
		} else if (!std::strcmp(argv[i], "--grace") && i + 1 < argc) {
			graceSeconds = std::atoi(argv[++i]);
		} else if (!std::strcmp(argv[i], "--lag-rtt") && i + 1 < argc) {
			lagRttMs = std::atoi(argv[++i]);
		} else if (!std::strcmp(argv[i], "--lag-silent") && i + 1 < argc) {
			lagSilentMs = std::atoi(argv[++i]);
		} else if (!std::strcmp(argv[i], "--quests") && i + 1 < argc) {
			catalogPath = argv[++i];
		} else if (!std::strcmp(argv[i], "--ledger") && i + 1 < argc) {
			ledgerPath = argv[++i];
		} else if (!std::strcmp(argv[i], "--name") && i + 1 < argc) {
			serverName = argv[++i];
		} else if (!std::strcmp(argv[i], "--password") && i + 1 < argc) {
			password = argv[++i];
		} else if (!std::strcmp(argv[i], "--campaign") && i + 1 < argc) {
			campaignDir = argv[++i];
		} else if (!std::strcmp(argv[i], "--exit-when-empty") && i + 1 < argc) {
			exitWhenEmpty = std::atoi(argv[++i]);
		} else if (!std::strcmp(argv[i], "--rendezvous") && i + 1 < argc) {
			rvHost = argv[++i];
			if (auto c = rvHost.rfind(':'); c != std::string::npos) {
				rvPort = static_cast<std::uint16_t>(std::atoi(rvHost.c_str() + c + 1));
				rvHost.resize(c);
			}
		} else if (!std::strcmp(argv[i], "--public")) {
			listed = true;
		} else if (!std::strcmp(argv[i], "--no-lan")) {
			lan = false;
		} else if (!std::strcmp(argv[i], "--allow-observers")) {
			allowObservers = true;
		} else if (!std::strcmp(argv[i], "--any-build")) {
			anyBuild = true;
		}
	}
	std::signal(SIGINT, [](int) { g_stop = 1; });
	std::signal(SIGTERM, [](int) { g_stop = 1; });

	auto host = Host::Listen(port, maxPeers);
	if (!host) {
		std::fprintf(stderr, "failed to listen on UDP %u\n", port);
		return 1;
	}
	std::printf("shieldkin-server %s listening on UDP %u (max %zu)\n", SK_BUILD_ID, port, maxPeers);
	// A campaign is a directory: campaign.txt (its name) and ledger.txt (the story so far).
	std::string campaignName;
	if (!campaignDir.empty()) {
		std::error_code ec;
		std::filesystem::create_directories(campaignDir, ec);
		const auto meta = std::filesystem::path(campaignDir) / "campaign.txt";
		if (std::FILE* f = std::fopen(meta.string().c_str(), "r")) {
			char line[512];
			while (std::fgets(line, sizeof line, f)) {
				if (!std::strncmp(line, "name=", 5)) {
					campaignName = line + 5;
					campaignName.erase(campaignName.find_last_not_of("\r\n") + 1);
				}
			}
			std::fclose(f);
		}
		if (campaignName.empty()) {
			campaignName = std::filesystem::path(campaignDir).filename().string();
			if (std::FILE* f = std::fopen(meta.string().c_str(), "w")) {
				std::fprintf(f, "name=%s\ncreated=%lld\n", campaignName.c_str(), static_cast<long long>(std::time(nullptr)));
				std::fclose(f);
			}
		}
		if (ledgerPath.empty()) {
			ledgerPath = (std::filesystem::path(campaignDir) / "ledger.txt").string();
		}
	}
	auto lanSocket = lan ? Datagram::Bind(kLanPort) : nullptr;
	if (lan && !lanSocket) {
		std::printf("lan: discovery port %u busy (another server here?); not visible on the LAN\n", kLanPort);
	}
	std::fflush(stdout);

	std::map<PeerHandle, Player> players;
	// Graceful reconnects: a dropped player is held here (not announced as gone) for --grace seconds;
	// a Hello carrying their session token brings them back as the same player.
	struct Away
	{
		Player                                p;
		std::chrono::steady_clock::time_point since;
	};
	std::map<std::uint64_t, Away> away;
	std::uint64_t                 resumes = 0, expired = 0;
	std::mt19937_64               tokens{ std::random_device{}() };
	std::uint16_t               nextPlayerId = 1;
	std::uint64_t               posesRelayed = 0, npcBatches = 0, npcEntriesDropped = 0, joinCounter = 0;
	std::map<std::uint32_t, NpcOwner> npcOwners;
	struct SpawnRec
	{
		std::uint16_t             owner{};
		std::vector<std::uint8_t> bytes;  // the original kSpawn message, replayed to late joiners
	};
	std::map<std::uint32_t, SpawnRec> spawns;  // NetId -> record (runtime-spawned actors in the world)
	std::uint64_t                     spawnsRejected = 0;
	// Campaign ledger: latest stage per quest, from the story authority only (shared-story.md).
	struct LedgerEntry
	{
		std::uint16_t stage{};
		std::uint32_t seq{};
	};
	std::map<std::uint32_t, LedgerEntry> ledger;
	// The quest catalogue: which quests exist and which stages each defines. With it, the server
	// validates every transition instead of trusting the executor (server-authoritative quests).
	struct CatalogQuest
	{
		std::string                  type;
		std::vector<std::uint16_t>   stages;
		std::string                  editorId;
	};
	std::map<std::uint32_t, CatalogQuest> catalog;
	if (!catalogPath.empty()) {
		if (std::FILE* f = std::fopen(catalogPath.c_str(), "r")) {
			char line[4096];
			while (std::fgets(line, sizeof line, f)) {
				char tag[4]{}, type[32]{}, stages[3000]{}, edid[256]{};
				unsigned id = 0, flags = 0;
				if (std::sscanf(line, "%3s %x %31s %u %2999s %255s", tag, &id, type, &flags, stages, edid) >= 4 && tag[0] == 'Q') {
					CatalogQuest q{ type, {}, edid };
					if (std::isdigit(static_cast<unsigned char>(stages[0]))) {
						for (char* t = std::strtok(stages, ","); t; t = std::strtok(nullptr, ",")) {
							q.stages.push_back(static_cast<std::uint16_t>(std::atoi(t)));
						}
					} else {
						q.editorId = stages;  // no stages: the editor id moved one column left
					}
					catalog[id] = std::move(q);
				}
			}
			std::fclose(f);
		}
		std::printf("quest catalogue: %zu quests from %s\n", catalog.size(), catalogPath.c_str());
	}
	std::uint64_t                        questRejected = 0;
	// Resume: the ledger holds every accepted change in order, so its last line per quest is the story.
	if (!ledgerPath.empty()) {
		if (std::FILE* f = std::fopen(ledgerPath.c_str(), "r")) {
			char line[256];
			while (std::fgets(line, sizeof line, f)) {
				unsigned q = 0, stage = 0, seq = 0;
				if (std::sscanf(line, "quest %x stage %u seq %u", &q, &stage, &seq) == 3) {
					ledger[q] = { static_cast<std::uint16_t>(stage), seq };
				}
			}
			std::fclose(f);
		}
		if (!campaignDir.empty()) {
			std::printf("campaign '%s': %zu quests restored from %s\n", campaignName.c_str(), ledger.size(), ledgerPath.c_str());
		}
	}
	std::FILE*                           ledgerFile = ledgerPath.empty() ? nullptr : std::fopen(ledgerPath.c_str(), "a");
	std::uint16_t               hostId = 0;  // world host: wins ownership of every NPC it simulates

	// The server is the only authority (it validates and records everything). It *delegates*
	// simulation: the world host runs world scripts, and each NPC is simulated by one game the
	// server picks (docs/design/world-model.md). Picks: the
	// earliest-joined willing player whose connection hasn't been bad for over a second.
	auto degraded = [&](const Player& p, std::chrono::steady_clock::time_point now) {
		return p.lagging && now - p.lagSince > std::chrono::seconds(1);
	};
	auto eligible = [&](const Player& p) { return p.joined && p.requestHost && !degraded(p, std::chrono::steady_clock::now()); };
	auto elect = [&] {
		std::uint16_t best = 0;
		std::uint64_t order = ~0ull;
		for (auto& [h, p] : players) {
			if (eligible(p) && p.joinOrder < order) {
				best = p.info.id;
				order = p.joinOrder;
			}
		}
		// Sticky: a healthy current host keeps the role (world scripts shouldn't hop between games).
		for (auto& [h, p] : players) {
			if (p.info.id == hostId && hostId && eligible(p)) {
				best = hostId;
			}
		}
		if (best != hostId) {
			hostId = best;
			std::printf("world host: #%u\n", hostId);
			host->Broadcast(Channel::kReliable, Encode(HostInfo{ hostId }), 0);
		}
	};
	auto                        lastStats = std::chrono::steady_clock::now();
	auto info = [&] {
		ServerInfo i{ kProtocolVersion, SK_BUILD_ID, serverName, campaignName, 0, static_cast<std::uint16_t>(maxPeers), !password.empty(), port };
		for (auto& [h, p] : players) {
			i.players += p.joined ? 1 : 0;
		}
		return i;
	};
	bool everJoined = false;
	// Rendezvous: our invite code and the token that proves it's ours on every heartbeat.
	std::string   inviteCode;
	std::uint64_t inviteToken = 0;
	auto          lastRegister = std::chrono::steady_clock::time_point{};
	// Relay ports to keep punching towards until a relayed player's ENet traffic flows (port, until).
	std::vector<std::pair<std::uint16_t, std::chrono::steady_clock::time_point>> relayPunches;
	auto lastRelayPunch = std::chrono::steady_clock::time_point{};
	auto punchRelays = [&] {
		const auto now = std::chrono::steady_clock::now();
		std::erase_if(relayPunches, [&](const auto& r) { return r.second <= now; });
		for (const auto& [relayPort, until] : relayPunches) {
			host->SendRaw(rvHost, relayPort, EncodeRvPunch());
		}
		lastRelayPunch = now;
	};
	std::chrono::steady_clock::time_point emptySince{};

	TransportCallbacks cb;
	cb.onConnect = [&](PeerHandle h) { players[h] = {}; };
	cb.onDisconnect = [&](PeerHandle h) {
		auto it = players.find(h);
		if (it != players.end() && it->second.joined) {
			if (graceSeconds > 0 && it->second.session && !it->second.bye) {
				std::printf("~ %s (#%u) dropped; their character waits %d s for them\n", it->second.info.name.c_str(), it->second.info.id, graceSeconds);
				away[it->second.session] = { it->second, std::chrono::steady_clock::now() };
			} else {
				std::printf("- %s (#%u) left\n", it->second.info.name.c_str(), it->second.info.id);
				host->Broadcast(Channel::kReliable, Encode(MsgType::kPeerLeft, it->second.info), h);
			}
		}
		if (it != players.end()) {
			for (auto& [fid, o] : npcOwners) {  // its NPCs are up for grabs at once (stale, not erased:
				if (o.owner == it->second.info.id) {  // the next owner must still be told it's a hand-over)
					o.lastReport = {};
				}
			}
		}
		players.erase(h);
		elect();
		std::fflush(stdout);
	};
	cb.onRaw = [&](const std::string&, std::uint16_t a_fromPort, const std::uint8_t* d, std::size_t n) {
		// (A forged answer could only change the code we print; the rendezvous keeps the real one.)
		if (auto r = DecodeRvRegistered(d, n); r && !rvHost.empty() && a_fromPort == rvPort) {
			if (r->code != inviteCode) {
				std::printf("rendezvous: invite code %s (seen at %s:%u)%s\n", r->code.c_str(), r->publicAddress.c_str(), r->publicPort,
					listed ? ", in the public list" : "");
				std::fflush(stdout);
			}
			inviteCode = r->code;
			inviteToken = r->token;
		} else if (auto o = DecodeRvRelayOpen(d, n); o && !rvHost.empty() && a_fromPort == rvPort) {
			// A player behind a symmetric NAT is coming through the rendezvous's relay: punch towards
			// that relay port (on the rendezvous's host) so the relay learns our public address for it.
			std::printf("relay: opening a path to the relay's port %u\n", o->port);
			std::fflush(stdout);
			relayPunches.emplace_back(o->port, std::chrono::steady_clock::now() + std::chrono::seconds(5));
			punchRelays();
		} else if (auto i = DecodeRvIntroduce(d, n); i && !rvHost.empty() && a_fromPort == rvPort) {
			// A client is joining by invite code: send towards it so our NAT lets its packets in.
			std::printf("punch: opening a path to %s:%u\n", i->address.c_str(), i->port);
			std::fflush(stdout);
			for (int k = 0; k < 3; ++k) {
				host->SendRaw(i->address, i->port, EncodeRvPunch());
			}
		}
	};
	cb.onReceive = [&](PeerHandle h, const std::uint8_t* d, std::size_t n) {
		auto type = PeekType(d, n);
		auto it = players.find(h);
		if (!type || it == players.end()) {
			return;
		}
		Player& p = it->second;
		p.lastHeard = std::chrono::steady_clock::now();
		if (!p.joined) {
			if (*type == MsgType::kInfoRequest) {  // a server browser: answer and let it go
				host->Send(h, Channel::kReliable, Encode(info()));
				host->Disconnect(h);
				return;
			}
			if (*type != MsgType::kHello) {
				return;
			}
			auto hello = DecodeHello(d, n);
			if (!hello || hello->protocol != kProtocolVersion) {
				host->Send(h, Channel::kReliable, Encode(Reject{ "protocol version mismatch: update Shield-Kin" }));
				host->Disconnect(h);
				return;
			}
			if (!anyBuild && hello->build != SK_BUILD_ID) {
				host->Send(h, Channel::kReliable, Encode(Reject{ "build mismatch: server " SK_BUILD_ID ", you " + hello->build }));
				host->Disconnect(h);
				return;
			}
			if (!password.empty() && hello->password != password) {
				host->Send(h, Channel::kReliable, Encode(Reject{ "wrong password" }));
				host->Disconnect(h);
				return;
			}
			// Coming back? From the waiting room, or taking over a connection that hasn't timed out yet.
			bool resumed = false;
			if (hello->resume) {
				if (auto a = away.find(hello->resume); a != away.end()) {
					const auto lastHeard = p.lastHeard;
					p = a->second.p;
					p.lastHeard = lastHeard;
					std::printf("^ %s (#%u) resumed after %.1f s\n", p.info.name.c_str(), p.info.id,
						std::chrono::duration<double>(std::chrono::steady_clock::now() - a->second.since).count());
					away.erase(a);
					resumed = true;
				} else {
					for (auto& [oh, op] : players) {
						if (oh != h && op.joined && op.session == hello->resume) {
							std::printf("^ %s (#%u) resumed on a new connection (old one not yet timed out)\n", op.info.name.c_str(), op.info.id);
							const auto lastHeard = p.lastHeard;
							p = op;
							p.lastHeard = lastHeard;
							const PeerHandle old = oh;
							players.erase(old);  // erase first: its disconnect callback then finds nothing to hold
							host->Disconnect(old);
							resumed = true;
							break;
						}
					}
				}
			}
			// `p` is this connection's entry; std::map keeps it valid when another entry is erased above.
			if (resumed) {
				++resumes;
				p.lagging = false;
			} else {
				p.info = { nextPlayerId++, hello->name, hello->runtime };
				p.joined = true;
				p.requestHost = hello->requestHost;
				p.observer = hello->observer && allowObservers;
				p.joinOrder = joinCounter++;
				p.session = tokens();
				everJoined = true;
			}
			Welcome w{ p.info.id, {}, p.session, resumed };
			for (auto& [oh, op] : players) {
				if (oh != h && op.joined) {
					w.peers.push_back(op.info);
				}
			}
			host->Send(h, Channel::kReliable, Encode(w));
			if (!resumed) {  // others never saw a resumed player leave
				host->Broadcast(Channel::kReliable, Encode(MsgType::kPeerJoined, p.info), h);
				std::printf("+ %s (#%u, %s) joined; %zu online\n", p.info.name.c_str(), p.info.id, RuntimeName(p.info.runtime), players.size());
			}
			host->Send(h, Channel::kReliable, Encode(HostInfo{ hostId }));
			for (auto& [nid, rec] : spawns) {  // late joiner: the world's runtime-spawned actors
				host->Send(h, Channel::kReliable, rec.bytes);
			}
			for (auto& [q, e] : ledger) {  // ... and the story so far
				host->Send(h, Channel::kReliable, Encode(QuestStage{ q, e.stage, e.seq }));
			}
			elect();
			std::fflush(stdout);
			return;
		}
		switch (*type) {
		case MsgType::kPose:
			if (auto pose = DecodePose(d, n)) {
				pose->playerId = p.info.id;  // never trust the client's claimed id
				p.space = pose->space;
				p.pos = pose->rootPos;
				const auto bytes = Encode(*pose);
				for (auto& [oh, op] : players) {
					if (oh != h && op.joined && Interested(op, pose->space, pose->rootPos, aoi)) {
						host->Send(oh, Channel::kPoses, bytes);
						++posesRelayed;
					}
				}
			}
			break;
		case MsgType::kNpcBatch:
			// Every client reports the actors its engine simulates; the server keeps one owner per
			// actor (the world host whenever it has it, else the first reporter until it goes
			// quiet) and relays only the owner's entries.
			if (auto b = DecodeNpcBatch(d, n)) {
				const auto now = std::chrono::steady_clock::now();
				NpcBatch   out{ b->tick, b->space, {} };
				NpcOwned   gained;
				// The owner keeps an NPC unless it goes quiet or starts lagging while this reporter is
				// healthy; the world host wins only while its own connection is good. A lagging game's
				// late burst (after a spike) is dropped, so it can't snatch NPCs back with stale state.
				auto ownerLagging = [&](std::uint16_t a_id) {
					for (auto& [oh, op] : players) {
						if (op.info.id == a_id) return op.lagging;
					}
					return true;
				};
				for (const auto& e : b->npcs) {
					auto& own = npcOwners[e.formId];
					const bool stale = own.owner == 0 || now - own.lastReport > kOwnerStale;
					const bool takeover = !p.lagging && (stale || p.info.id == hostId || ownerLagging(own.owner));
					if (own.owner == p.info.id || takeover) {
						if (own.owner != p.info.id && own.owner != 0) {
							gained.formIds.push_back(e.formId);  // hand-over: tell the new owner now
						}
						own.owner = p.info.id;
						own.lastReport = now;
						out.npcs.push_back(e);
					} else {
						++npcEntriesDropped;  // someone else is this actor's authority
					}
				}
				if (!out.npcs.empty()) {
					// Per receiver: only the entries in its interest (same space, within the radius).
					for (auto& [oh, op] : players) {
						if (oh == h || !op.joined) {
							continue;
						}
						NpcBatch mine{ out.tick, out.space, {} };
						for (const auto& e : out.npcs) {
							if (Interested(op, out.space, e.pos, aoi)) {
								mine.npcs.push_back(e);
							}
						}
						if (!mine.npcs.empty()) {
							host->Send(oh, Channel::kWorld, Encode(mine));
						}
					}
					++npcBatches;
				}
				if (!gained.formIds.empty()) {
					host->Send(h, Channel::kReliable, Encode(gained));
				}
			}
			break;
		case MsgType::kSpawn:
			if (auto sp = DecodeSpawn(d, n)) {
				// A NetId names its creator: nobody can spawn (or overwrite) another player's actors.
				if (!IsNetId(sp->netId) || ((sp->netId >> 16) & 0xFF) != (p.info.id & 0xFF) || spawns.contains(sp->netId)) {
					++spawnsRejected;
					break;
				}
				spawns[sp->netId] = { p.info.id, std::vector<std::uint8_t>(d, d + n) };
				host->Broadcast(Channel::kReliable, std::vector<std::uint8_t>(d, d + n), h);
			}
			break;
		case MsgType::kDespawn:
			if (auto ds = DecodeDespawn(d, n)) {
				auto it = spawns.find(ds->netId);
				const auto own = npcOwners.find(ds->netId);
				const bool allowed = it != spawns.end() &&
				                     (it->second.owner == p.info.id || (own != npcOwners.end() && own->second.owner == p.info.id));
				if (!allowed) {
					++spawnsRejected;
					break;
				}
				spawns.erase(it);
				npcOwners.erase(ds->netId);
				host->Broadcast(Channel::kReliable, std::vector<std::uint8_t>(d, d + n), h);
			}
			break;
		case MsgType::kQuestStage:
			if (auto qs = DecodeQuestStage(d, n)) {
				if (!catalog.empty()) {  // validate against what the quest actually is
					auto cq = catalog.find(qs->quest);
					if (cq == catalog.end() ||
						(!cq->second.stages.empty() && std::find(cq->second.stages.begin(), cq->second.stages.end(), qs->stage) == cq->second.stages.end() && qs->stage != 0)) {
						++questRejected;
						std::printf("quest %08X stage %u rejected: %s\n", qs->quest, qs->stage, cq == catalog.end() ? "unknown quest" : "stage not defined by the quest");
						break;
					}
				}
				auto& e = ledger[qs->quest];
				if (p.info.id != hostId || (e.seq && qs->seq <= e.seq)) {
					++questRejected;  // not the story authority, or a stale/duplicate change
					break;
				}
				e = { qs->stage, qs->seq };
				if (ledgerFile) {
					std::fprintf(ledgerFile, "quest %08X stage %u seq %u by #%u\n", qs->quest, qs->stage, qs->seq, p.info.id);
					std::fflush(ledgerFile);
				}
				host->Broadcast(Channel::kReliable, std::vector<std::uint8_t>(d, d + n), h);
			}
			break;
		case MsgType::kBye:
			p.bye = true;
			break;
		case MsgType::kModEvent:
			if (auto ev = DecodeModEvent(d, n)) {
				ev->sender = p.info.id;
				const auto bytes = Encode(*ev);
				if (ev->target == kBroadcast) {
					host->Broadcast(Channel::kReliable, bytes, h);
				} else {
					for (auto& [oh, op] : players) {
						if (op.joined && op.info.id == ev->target) {
							host->Send(oh, Channel::kReliable, bytes);
						}
					}
				}
			}
			break;
		default:
			break;
		}
	};

	auto printStats = [&](std::chrono::steady_clock::time_point now) {
		std::map<std::uint16_t, int> owned;
		for (auto& [id, o] : npcOwners) {
			if (now - o.lastReport <= kOwnerStale) {
				++owned[o.owner];
			}
		}
		std::string own;
		for (auto& [pid, c] : owned) {
			own += " #" + std::to_string(pid) + "=" + std::to_string(c);
		}
		std::printf("sessions: %zu away, %llu resumed, %llu expired\n", away.size(), static_cast<unsigned long long>(resumes),
			static_cast<unsigned long long>(expired));
		std::printf("stats: %zu connected, %llu poses relayed, %llu npc batches relayed (%llu entries dropped: not owner), host #%u, owners:%s, spawns %zu (%llu rejected), quests %zu (%llu rejected)\n",
			players.size(), static_cast<unsigned long long>(posesRelayed), static_cast<unsigned long long>(npcBatches),
			static_cast<unsigned long long>(npcEntriesDropped), hostId, own.empty() ? " none" : own.c_str(), spawns.size(),
			static_cast<unsigned long long>(spawnsRejected), ledger.size(), static_cast<unsigned long long>(questRejected));
		std::fflush(stdout);
	};

	auto lastHealth = std::chrono::steady_clock::now();
	auto checkHealth = [&](std::chrono::steady_clock::time_point now) {
		for (auto it = away.begin(); it != away.end();) {  // the wait is over: now they've left
			if (now - it->second.since > std::chrono::seconds(graceSeconds)) {
				std::printf("- %s (#%u) left (did not return within %d s)\n", it->second.p.info.name.c_str(), it->second.p.info.id, graceSeconds);
				host->Broadcast(Channel::kReliable, Encode(MsgType::kPeerLeft, it->second.p.info), 0);
				++expired;
				it = away.erase(it);
			} else {
				++it;
			}
		}
		bool changed = false;
		for (auto& [h, p] : players) {
			if (!p.joined) {
				continue;
			}
			const auto silent = std::chrono::duration_cast<std::chrono::milliseconds>(now - p.lastHeard).count();
			const auto rtt = host->RoundTripMs(h);
			const bool bad = silent > lagSilentMs || rtt > static_cast<std::uint32_t>(lagRttMs);
			if (bad) {
				p.healthySince = {};
				if (!p.lagging) {
					p.lagging = true;
					p.lagSince = now;
					std::printf("lag: %s (#%u) lagging (rtt %u ms, silent %lld ms)\n", p.info.name.c_str(), p.info.id, rtt, static_cast<long long>(silent));
				}
			} else if (p.lagging) {
				if (p.healthySince == std::chrono::steady_clock::time_point{}) {
					p.healthySince = now;
				} else if (now - p.healthySince > std::chrono::seconds(2)) {
					p.lagging = false;
					std::printf("lag: %s (#%u) recovered (rtt %u ms)\n", p.info.name.c_str(), p.info.id, rtt);
					changed = true;
				}
			}
			if (p.lagging && p.info.id == hostId && degraded(p, now)) {
				changed = true;  // the host's connection is bad: hand world authority on
			}
		}
		if (changed) {
			elect();
			std::fflush(stdout);
		}
		// A hosted server stays up while anyone is online or their character is waiting for them.
		if (exitWhenEmpty > 0 && everJoined) {
			const bool empty = away.empty() && std::none_of(players.begin(), players.end(), [](auto& e) { return e.second.joined; });
			if (!empty) {
				emptySince = {};
			} else if (emptySince == std::chrono::steady_clock::time_point{}) {
				emptySince = now;
			} else if (now - emptySince > std::chrono::seconds(exitWhenEmpty)) {
				std::printf("empty for %d s: shutting down (campaign saved)\n", exitWhenEmpty);
				g_stop = 1;
			}
		}
	};

	std::vector<std::uint8_t> datagram;
	Datagram::From            from;
	while (!g_stop) {
		host->Service(cb, 5);
		// Heartbeat every 5 s (keeps the code and the listing alive, and the NAT mapping open); until the
		// rendezvous has answered once, retry every second so a lost first packet costs a second, not five.
		if (!relayPunches.empty() && std::chrono::steady_clock::now() - lastRelayPunch > std::chrono::milliseconds(500)) {
			punchRelays();  // a lost punch must not cost the player their join
		}
		const auto every = inviteCode.empty() ? std::chrono::seconds(1) : std::chrono::seconds(5);
		if (auto now = std::chrono::steady_clock::now(); !rvHost.empty() && now - lastRegister > every) {
			lastRegister = now;
			host->SendRaw(rvHost, rvPort, Encode(RvRegister{ info(), listed, inviteCode, inviteToken }));
		}
		while (lanSocket && lanSocket->Receive(datagram, from)) {  // LAN discovery
			if (PeekType(datagram.data(), datagram.size()) == MsgType::kInfoRequest) {
				lanSocket->SendTo(from.address, from.port, Encode(info()));
			}
		}
		if (auto now = std::chrono::steady_clock::now(); now - lastHealth > std::chrono::milliseconds(100)) {
			lastHealth = now;
			checkHealth(now);
		}
		if (auto now = std::chrono::steady_clock::now(); now - lastStats > std::chrono::seconds(10)) {
			lastStats = now;
			printStats(now);
		}
	}
	printStats(std::chrono::steady_clock::now());  // final numbers (tests and short sessions)
	std::printf("shutting down\n");
	return 0;
}
