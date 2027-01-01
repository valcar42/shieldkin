#include "Net.h"
#include "Arbitration.h"
#include "Talk.h"
#include "EngineBarks.h"
#include "Coop.h"
#include "Corpses.h"
#include "Pickpocket.h"
#include "Grudges.h"
#include "Clock.h"
#include "Travel.h"
#include "Sim.h"
#include "BrawlBodies.h"
#include "StatePipe.h"
#include "DeathRelay.h"
#include "Harm.h"

#include "Gates.h"
#include "MainThread.h"
#include "PuppetRules.h"

#include "sk/net/Delivery.h"
#include "sk/net/Join.h"
#include "sk/net/ServerTick.h"
#include "sk/net/Timeline.h"
#include "sk/net/Transport.h"

#include "Avatars.h"
#include "Gestures.h"
#include "Npcs.h"
#include "Spawns.h"
#include "Appearance.h"
#include "Quests.h"
#include "Story.h"
#include "Vote.h"
#include "Party.h"
#include "Doors.h"
#include "Dm.h"
#include "Errands.h"
#include "Loadouts.h"
#include "Grants.h"
#include "Gifts.h"
#include "NewRun.h"
#include "QuestCarry.h"
#include "Replica.h"
#include "Unresolved.h"

#include <atomic>
#include <deque>
#include <map>
#include <thread>
#include <set>
#include <mutex>

namespace shieldkin::net
{
	using namespace sk::net;

	namespace
	{
		constexpr float kUnitsToMetres = 0.0142875f;  // Skyrim unit = 1/70 yard

		struct Config
		{
			bool          enabled{ false };
			std::string   server{ "127.0.0.1" };
			std::uint16_t port{ 7777 };
			std::string   name{ "Dragonborn" };
			bool          requestHost{ true };  // willing to be world host (the server delegates world simulation)
			std::string   password;             // the server's password, if it has one
			std::string   invite;               // join by invite code instead of Server/Port (PLAN 6.31)
			std::string   rendezvous;           // where invite codes are resolved: host[:port]
			bool          relayOnly{ false };   // dev: always join through the relay (exercise it on a LAN)
		};

		Config LoadConfig()
		{
			constexpr auto path = "Data/SKSE/Plugins/ShieldKin.ini";
			char  buf[256]{};
			Config c;
			c.enabled = GetPrivateProfileIntA("Net", "Enabled", 0, path) != 0;
			GetPrivateProfileStringA("Net", "Server", c.server.c_str(), buf, sizeof buf, path);
			c.server = buf;
			c.port = static_cast<std::uint16_t>(GetPrivateProfileIntA("Net", "Port", c.port, path));
			GetPrivateProfileStringA("Net", "Name", c.name.c_str(), buf, sizeof buf, path);
			c.name = buf;
			c.requestHost = GetPrivateProfileIntA("Net", "Host", 1, path) != 0;
			// Several games from one install (test players beside the headset): SHIELDKIN_NAME / SHIELDKIN_HOST override.
			if (const char* n = std::getenv("SHIELDKIN_NAME"); n && *n) {
				c.name = n;
			}
			if (const char* h = std::getenv("SHIELDKIN_HOST"); h && *h) {
				c.requestHost = *h != '0';
			}
			GetPrivateProfileStringA("Net", "Password", "", buf, sizeof buf, path);
			c.password = buf;
			GetPrivateProfileStringA("Net", "Invite", "", buf, sizeof buf, path);
			c.invite = buf;
			GetPrivateProfileStringA("Net", "Rendezvous", "", buf, sizeof buf, path);
			c.rendezvous = buf;
			c.relayOnly = GetPrivateProfileIntA("Net", "RelayOnly", 0, path) != 0;
			return c;
		}

		Quat ToQuat(const RE::NiMatrix3& m)
		{
			const auto& e = m.entry;
			Quat        q;
			const float tr = e[0][0] + e[1][1] + e[2][2];
			if (tr > 0.0f) {
				const float s = std::sqrt(tr + 1.0f) * 2.0f;
				q = { (e[2][1] - e[1][2]) / s, (e[0][2] - e[2][0]) / s, (e[1][0] - e[0][1]) / s, 0.25f * s };
			} else if (e[0][0] > e[1][1] && e[0][0] > e[2][2]) {
				const float s = std::sqrt(1.0f + e[0][0] - e[1][1] - e[2][2]) * 2.0f;
				q = { 0.25f * s, (e[0][1] + e[1][0]) / s, (e[0][2] + e[2][0]) / s, (e[2][1] - e[1][2]) / s };
			} else if (e[1][1] > e[2][2]) {
				const float s = std::sqrt(1.0f + e[1][1] - e[0][0] - e[2][2]) * 2.0f;
				q = { (e[0][1] + e[1][0]) / s, 0.25f * s, (e[1][2] + e[2][1]) / s, (e[0][2] - e[2][0]) / s };
			} else {
				const float s = std::sqrt(1.0f + e[2][2] - e[0][0] - e[1][1]) * 2.0f;
				q = { (e[0][2] + e[2][0]) / s, (e[1][2] + e[2][1]) / s, 0.25f * s, (e[1][0] - e[0][1]) / s };
			}
			return q;
		}

		// Node transform relative to the player root, in metres, in the body-local frame (+x right,
		// +y forward, +z up; Skyrim headings are clockwise). Rotation stays world-space.
		Transform RelativeTo(const RE::NiNode* a_node, const RE::NiPoint3& a_root, float a_yaw)
		{
			Transform t;
			if (!a_node) {
				return t;
			}
			const auto d = (a_node->world.translate - a_root) * kUnitsToMetres;
			t.pos = ToLocal({ d.x, d.y, d.z }, a_yaw);
			t.rot = ToQuat(a_node->world.rotate);
			return t;
		}

		// Runs on the main thread (mainthread::PostLatest) so engine reads are safe.
		Pose SampleLocal()
		{
			Pose  p;
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!player || !player->Is3DLoaded()) {
				return p;
			}
			const auto root = player->GetPosition();
			p.space = replica::SpaceOf(player);
			p.fingers = gestures::Fingers();
			p.rootPos = { root.x, root.y, root.z };
			p.rootYaw = player->GetAngleZ();
#ifdef ENABLE_SKYRIM_VR
			if (REL::Module::IsVR()) {
				if (const auto* vr = player->GetVRNodeData()) {
					p.hmd = RelativeTo(vr->UprightHmdNode.get(), root, p.rootYaw);
					p.left = RelativeTo(vr->LeftWandNode.get(), root, p.rootYaw);
					p.right = RelativeTo(vr->RightWandNode.get(), root, p.rootYaw);
				}
			}
#endif
			return p;
		}

		double NowSeconds()
		{
			return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
		}

		std::mutex                              g_remoteLock;
		std::map<std::uint16_t, SnapshotBuffer> g_remote;
		std::map<std::uint16_t, double>         g_remoteAt;  // when each one's newest pose arrived
		std::map<std::uint16_t, std::string> g_names;
		// Players who left this session. Poses travel unreliably and can arrive after the (reliable)
		// "left" message on real networks; without this a late pose respawns a ghost body nobody removes.
		// The server never reuses a player id within its lifetime, so this only resets on a new Welcome.
		std::set<std::uint16_t>              g_departed;
		std::mutex                    g_sampleLock;
		Pose                          g_sample;
		std::atomic<bool>             g_sampleReady{ false };
		// Poses and world reports carry the time they were sampled, in 45 Hz ticks of this clock: a game running
		// below 45 fps samples less often, and a tick per sample made its replicas play 45/fps too fast
		// (m6t at ~18 fps: 2.5x, extrapolated ahead and snapped back each pose; the "teleporting").
		const auto                    g_tickZero = std::chrono::steady_clock::now();

		// ---- delivery (docs/design/delivery.md; [Experimental] Delivery=1) ------------------------------------------------------------
		// The shared timeline: the server's clock, estimated by pings (sk/net/Timeline.h). Used on the game thread (stamps, ticks) and the
		// net thread (pings, playback), so it is locked.
		std::mutex                       g_syncLock;
		sk::net::timeline::ClockSync     g_sync;
		sk::net::servertick::TickClock   g_tick;                     // (round 447; under g_syncLock) the server's one clock, from the answers' tick
		std::uint32_t                    g_mySeq = 0;                // (under g_syncLock) our own sequence number for stamped messages
		constexpr double                 kPlaybackDelay = 0.150;     // replicas render this far behind (Npcs.cpp kNpcDelay)
		constexpr double                 kSentWindow = 45.0;         // what we sent lately, for a resume (the server's outbox window)
		std::deque<std::pair<double, std::vector<std::uint8_t>>> g_sentRing;  // net thread: reliable messages flushed to the server
		struct DeliveryStats
		{
			std::uint64_t twins{}, news{}, resent{}, held{}, clamped{}, notStamped{};
		};
		DeliveryStats g_dstats;  // net thread

		bool Synced(double* a_playback = nullptr)
		{
			std::scoped_lock l(g_syncLock);
			if (a_playback) {
				*a_playback = g_sync.Synced() ? g_sync.ServerNow(NowSeconds()) - kPlaybackDelay : 0.0;
			}
			return g_sync.Synced();
		}

		// Poses and world reports carry the tick they were sampled at: with Delivery on and the clock synced, the server's tick (one
		// timeline for every game), else this game's own 45 Hz clock.
		std::uint32_t                 ClockTick()
		{
			if (gates::Get().delivery) {
				std::scoped_lock l(g_syncLock);
				if (g_sync.Synced()) {
					return g_sync.Tick(NowSeconds());
				}
			}
			return static_cast<std::uint32_t>((std::chrono::steady_clock::now() - g_tickZero) / std::chrono::microseconds(22222));
		}
		std::atomic<std::uint16_t>    g_myId{ 0 }, g_hostId{ 0 };
		std::atomic<std::uint32_t>    g_joins{ 0 };   // welcomes received: a new connection even when the server gives the same id again
		std::atomic<std::uint32_t>    g_sessions{ 0 };  // welcomes that did not resume our session: a restarted server (its ids count afresh) or a new session
		std::atomic<std::uint32_t>    g_mySpace{ 0 };
		std::mutex                    g_npcOutLock;
		std::vector<NpcBatch>         g_npcOut;  // sampled on the game thread, sent by the net thread
		std::vector<std::vector<std::uint8_t>> g_reliableOut;  // game-thread messages (spawns, ...)

		bool IsHost() { return g_myId != 0 && g_myId == g_hostId; }

		std::atomic<Host*>      g_host{ nullptr };  // for Shutdown(); owned by the net thread
		std::atomic<PeerHandle> g_server{ 0 };

		std::atomic<bool>       g_leave{ false }, g_left{ false };  // (r847) the player left on purpose: asked, and done
		std::atomic_bool        g_enabled{ false };

		DWORD WINAPI NetThread(LPVOID a_param)
		{
			const Config cfg = *static_cast<Config*>(a_param);
			delete static_cast<Config*>(a_param);
			// Opens the connection: by invite code (resolve, punch, connect, relay fallback: the same
			// sequence as the test bots, sk/net/Join.h) or straight to Server:Port. Returns the host and,
			// when the invite's direct probe already connected, that peer (it still needs its Hello).
			auto open = [&cfg]() -> std::pair<std::unique_ptr<Host>, PeerHandle> {
				if (cfg.invite.empty()) {
					logger::info("net: connecting to {}:{} as '{}'", cfg.server, cfg.port, cfg.name);
					return { Host::Connect(cfg.server, cfg.port), 0 };
				}
				if (cfg.rendezvous.empty()) {
					logger::error("net: [Net] Invite is set but Rendezvous isn't: don't know where to look up {}", cfg.invite);
					return { nullptr, 0 };
				}
				JoinOptions o;
				o.rendezvous = cfg.rendezvous;
				o.relayOnly = cfg.relayOnly;
				std::string error;
				auto        joined = JoinByInvite(cfg.invite, o, &error, [](const std::string& a_line) { logger::info("net: {}", a_line); });
				if (!joined) {
					logger::warn("net: invite {}: {}", cfg.invite, error);
					return { nullptr, 0 };
				}
				logger::info("net: joining '{}' as '{}'{}", joined->server.info.name, cfg.name, joined->relayed ? " through the relay" : "");
				return { std::move(joined->host), joined->connected };
			};
			try {
				auto             opened = open();
				auto             host = std::move(opened.first);  // (not a structured binding: lambdas below capture it)
				const PeerHandle early = opened.second;
				if (!host && cfg.invite.empty()) {
					logger::error("net: could not create client for {}:{}", cfg.server, cfg.port);
					return 0;
				}
				g_host = host.get();
				PeerHandle    server = 0;
				std::uint16_t myId = 0;
				std::uint32_t tick = 0, lastPoseTick = 0, rxSinceReport = 0, lateAfterLeave = 0;
				std::uint64_t session = 0;  // from Welcome; presented on reconnect so we come back as ourselves
				auto          nextPose = std::chrono::steady_clock::now();
				// Reconnect: a dropped session heals itself (backoff 1, 2, 4 .. 10 s). Also covers a
				// first connect that never completes.
				auto          attemptStarted = nextPose;
				auto          lastRx = nextPose;
				int           backoff = 1;
				auto          nextReport = nextPose + std::chrono::seconds(5);

				// Every ModEvent goes to every feature (each ignores namespaces not its own).
				auto dispatchMod = [](const ModEvent& m) {
					party::OnModEvent(m);
					quests::OnWorldEvent(m);
					story::OnModEvent(m);  // (r1030)
					doors::OnModEvent(m);
					errands::OnModEvent(m);
					loadouts::OnModEvent(m);
					grants::OnModEvent(m);
					gifts::OnModEvent(m);
					questcarry::OnModEvent(m);
					dm::OnModEvent(m);
					coop::OnModEvent(m);
					pickpocket::OnModEvent(m);  // (r894)
					gestures::OnModEvent(m);    // (r1015)
					grudges::OnModEvent(m);
					arbitration::OnModEvent(m);
					talk::OnModEvent(m);
					enginebarks::OnModEvent(m);  // (r899)
					vote::OnModEvent(m);
					deathrelay::OnModEvent(m);
					statepipe::OnModEvent(m);
					avatars::OnModEvent(m);
					npcs::OnModEvent(m);
					corpses::OnModEvent(m);  // (r1098)
					harm::OnModEvent(m);
					brawl::bodies::OnModEvent(m);  // (r979: the fights' knock-downs)
					clock::OnModEvent(m);
					travel::OnModEvent(m);
					sim::OnModEvent(m);
				};
				// Stamped ModEvents held until our playback time reaches their tick (sk::net::delivery::Decide); net thread only.
				sk::net::delivery::Holder<ModEvent> tickHeld(4096);
				const sk::net::delivery::Policy     factPolicy{};  // never too late (a fact, or an event whose handler holds it itself)
				bool                                resumedSession = false;
				bool                                serverResumes = false;  // the server said it keeps an outbox (caps)
				double                              nextSync = 0.0;

				TransportCallbacks cb;
				cb.onConnect = [&](PeerHandle h) {
					server = h;
					g_server = h;
					const auto rt = REL::Module::IsVR() ? Runtime::kVR : (REL::Module::IsAE() ? Runtime::kAE : Runtime::kSE);
					host->Send(h, Channel::kReliable, Encode(Hello{ kProtocolVersion, SK_BUILD_ID, cfg.name, rt, cfg.requestHost, false, session, cfg.password }));
				};
				cb.onDisconnect = [&](PeerHandle) {
					const auto silent = std::chrono::duration<float>(std::chrono::steady_clock::now() - lastRx).count();
					logger::warn("net: disconnected (last message {:.1f}s ago); reconnecting in {}s", silent, backoff);
					server = 0;
					g_server = 0;
					myId = 0;
					story::OnLinkLost();  // (r1060)
					{
						std::scoped_lock sl(g_syncLock);
						g_tick.Reset();  // (round 447) the next server's clock is learned afresh (a restarted one starts at tick 0)
						g_tick.SetScale(1.0);  // (r645) and its time scale: a server at N says so again on the join
					}
					g_myId = 0;
					g_hostId = 0;
					{
						std::scoped_lock l(g_remoteLock);  // the old session's players go; bodies release on silence
						g_remote.clear();
						g_remoteAt.clear();
						g_names.clear();
					}
					attemptStarted = std::chrono::steady_clock::now() + std::chrono::seconds(backoff) - std::chrono::seconds(5);
					backoff = (std::min)(backoff * 2, 10);
				};
				cb.onReceive = [&](PeerHandle a_peer, const std::uint8_t* d, std::size_t n) {
					lastRx = std::chrono::steady_clock::now();
					const auto type = PeekType(d, n).value_or(MsgType{});
					if (type == MsgType::kTimeSync && (gates::Get().delivery || gates::Get().serverTick)) {
						if (auto t = DecodeTimeSync(d, n); t && t->serverTime) {
							std::scoped_lock l(g_syncLock);
							if (gates::Get().delivery) {
								g_sync.AddSample(t->clientSent / 1e6, t->serverTime / 1e6, NowSeconds());
							}
							if (gates::Get().serverTick && t->hasTick) {  // (round 447: an old server's answer has no tick: the clock follows arrivals)
								g_tick.AddSample(t->clientSent / 1e6, t->serverTick, NowSeconds());
							}
						}
						return;
					}
					// (r516) the server's caps: always read and acted on (the host-puppet handshake, world_strict); only the resume resend
					// below is the delivery feature's own and needs Delivery=1 (PuppetRules.h RouteCaps: "caps seen" is not "delivery on")
					if (type == MsgType::kModEvent) {
						if (auto m = DecodeModEvent(d, n); m && shieldkin::puppet::CapsMessage(m->ns, m->name)) {
							const auto route = shieldkin::puppet::RouteCaps(gates::Get().delivery, m->payload);
							static int capsLogged = 0;
							if (capsLogged++ < 50) {
								logger::info("net: caps: {} (Delivery {}: resume {}; host_puppet {}, world_strict {})", m->payload, gates::Get().delivery ? 1 : 0,
									route.resume ? "used" : "not used", route.hostPuppet ? 1 : 0, route.worldStrict ? 1 : 0);
							}
							serverResumes = route.resume;
							quests::OnCaps(m->payload);  // (round 331/497: `host_puppet` -> the answer; r513: `world_strict`)
							if (serverResumes && resumedSession && server) {
								for (auto& [at, bytes] : g_sentRing) {  // what we sent lately: the server applies what the drop ate, skips the rest
									std::string hex;
									hex.reserve(bytes.size() * 2);
									for (auto b : bytes) {
										hex += std::format("{:02x}", b);
									}
									host->Send(server, Channel::kReliable, Encode(ModEvent{ myId, kBroadcast, "shieldkin.replay", "r", std::move(hex) }));
									++g_dstats.resent;
								}
								logger::info("net: resumed: {} messages we sent lately sent again", g_sentRing.size());
							}
						}
					}
					if (gates::Get().delivery) {
						static sk::net::delivery::Recent recent(90.0);  // what arrived lately (a resume's replayed twins are skipped)
						if (type == MsgType::kModEvent) {
							if (auto m = DecodeModEvent(d, n); m && m->ns == "shieldkin.replay" && m->name == "r") {
								std::vector<std::uint8_t> inner;
								inner.reserve(m->payload.size() / 2);
								for (std::size_t k = 0; k + 1 < m->payload.size(); k += 2) {
									inner.push_back(static_cast<std::uint8_t>(std::strtoul(m->payload.substr(k, 2).c_str(), nullptr, 16)));
								}
								if (recent.Twin(sk::net::delivery::Fnv1a(inner.data(), inner.size()), NowSeconds())) {
									++g_dstats.twins;
								} else if (PeekType(inner.data(), inner.size()) != MsgType::kModEvent || !DecodeModEvent(inner.data(), inner.size()) ||
								           DecodeModEvent(inner.data(), inner.size())->ns != "shieldkin.replay") {
									++g_dstats.news;
									cb.onReceive(a_peer, inner.data(), inner.size());  // (what the drop ate: through the normal path)
								}
								return;
							}
						}
						if (type != MsgType::kPose && type != MsgType::kNpcBatch && type != MsgType::kBody) {
							recent.Note(sk::net::delivery::Fnv1a(d, n), NowSeconds());
						}
					}
					switch (type) {
					case MsgType::kBody:  // the server's ragdolls and moving items (BrawlBodies.h)
						brawl::bodies::OnMessage(d, n);
						break;
					case MsgType::kWelcome:
						if (auto w = DecodeWelcome(d, n)) {
							myId = w->yourId;
							g_myId = myId;
							++g_joins;
							backoff = 1;
							session = w->session;
							logger::info("net: {} as #{} ({} others here)", w->resumed ? "resumed" : "joined", myId, w->peers.size());
							resumedSession = w->resumed;
							if (!w->resumed) {
								++g_sessions;
							}
							serverResumes = false;  // (until the server's caps say so again)
							if (!w->resumed) {
								std::scoped_lock sl(g_syncLock);
								g_sync.Reset();  // a new session: a new timeline
								tickHeld = sk::net::delivery::Holder<ModEvent>(4096);
								unresolved::Forget("a new session");
							}
							newrun::OnWelcome(w->resumed);  // (r1097; not under g_syncLock: each module takes its own lock)
							story::OnWelcome(w->resumed);  // (r1030, r1060: this server says its stages and which quests it has over; before anything it tells)
							quests::OnWelcome(w->serverRunsQuests);
							std::scoped_lock l(g_remoteLock);
							g_departed.clear();
							for (auto& p : w->peers) {
								g_names[p.id] = p.name;
							}
						}
						break;
					case MsgType::kReject:
						if (auto r = DecodeReject(d, n)) {
							logger::error("net: rejected: {}", r->reason);
						}
						break;
					case MsgType::kPeerJoined:
						if (auto p = DecodePeer(d, n)) {
							logger::info("net: + {} (#{})", p->name, p->id);
							std::scoped_lock l(g_remoteLock);
							g_names[p->id] = p->name;
						}
						break;
					case MsgType::kPeerLeft:
						if (auto p = DecodePeer(d, n)) {
							logger::info("net: - {} (#{})", p->name, p->id);
							std::scoped_lock l(g_remoteLock);
							g_remote.erase(p->id);
							g_remoteAt.erase(p->id);
							g_names.erase(p->id);
							g_departed.insert(p->id);
						}
						break;
					case MsgType::kHost:
						if (auto hi = DecodeHost(d, n)) {
							g_hostId = hi->hostId;
							logger::info("net: world host is #{}{}", hi->hostId, IsHost() ? " (me: NPCs run here)" : "");
						}
						break;
					case MsgType::kSpawn:
						if (auto sp = DecodeSpawn(d, n)) {
							spawns::OnSpawn(*sp);
						}
						break;
					case MsgType::kDespawn:
						if (auto ds = DecodeDespawn(d, n)) {
							spawns::OnDespawn(ds->netId);
						}
						break;
					case MsgType::kQuestStage:
						if (auto qs = DecodeQuestStage(d, n)) {
							story::OnAuthorityStage(*qs);
							quests::OnServerStage(qs->quest, qs->stage);
						}
						break;
					case MsgType::kAppearance:
						if (auto ap = DecodeAppearance(d, n)) {
							appearance::OnAppearance(std::move(*ap));
						}
						break;
					case MsgType::kDecisions:
						if (auto dc = DecodeDecisions(d, n)) {
							quests::OnDecisions(std::move(*dc));
						}
						break;
					case MsgType::kLoadOrder:
						if (auto lo = DecodeLoadOrder(d, n)) {
							quests::OnLoadOrder(std::move(lo->plugins));
						}
						break;
					case MsgType::kEngineCmd:
						if (auto c = DecodeEngineCmd(d, n)) {
							quests::OnCommand(std::move(*c));
						}
						break;
					case MsgType::kWorldWatch:
						if (auto w = DecodeWorldWatch(d, n)) {
							story::OnWatch(*w);
						}
						break;
					case MsgType::kVoteOpen:
						if (auto v = DecodeVoteOpen(d, n)) {
							vote::OnOpen(std::move(*v));
						}
						break;
					case MsgType::kVoteStatus:
						if (auto v = DecodeVoteStatus(d, n)) {
							vote::OnStatus(std::move(*v));
						}
						break;
					case MsgType::kVoteResult:
						if (auto v = DecodeVoteResult(d, n)) {
							vote::OnResult(std::move(*v));
						}
						break;
					case MsgType::kModEvent:  // (party calls; other mods' events pass by)
						if (auto m = DecodeModEvent(d, n)) {
							double playback = 0.0;
							if (gates::Get().delivery && m->tick != 0 && Synced(&playback)) {
								// hold until our playback reaches its tick (in step with the replicas it belongs to), in (tick, sender, seq) order
								const auto due = sk::net::delivery::Decide(m->tick, playback, sk::net::delivery::Kind::kFact, factPolicy);
								if (due.action == sk::net::delivery::Action::kHold || due.action == sk::net::delivery::Action::kClamp) {
									if (due.action == sk::net::delivery::Action::kClamp && g_dstats.clamped++ < 20) {
										logger::warn("net: {}.{} from #{} is stamped {:.2f} s ahead of our playback: held only 2 s (a clock gone wrong?)", m->ns, m->name,
											m->sender, sk::net::timeline::ToSeconds(m->tick) - playback);
									}
									++g_dstats.held;
									const auto sender = m->sender;
									const sk::net::timeline::Stamp st{ m->tick, m->seq };
									tickHeld.Put(sk::net::delivery::EventKey(sender, m->seq), sender, st, due.at, NowSeconds() + 30.0, std::move(*m));
									break;
								}
							} else if (gates::Get().delivery && m->tick == 0) {
								++g_dstats.notStamped;
							}
							dispatchMod(*m);
						}
						break;
					case MsgType::kNpcOwned:
						if (auto o = DecodeNpcOwned(d, n)) {
							logger::info("net: now authority for {} more actors", o->formIds.size());
							npcs::OnOwned(o->formIds);
						}
						break;
					case MsgType::kNpcBatch:  // the server only relays entries we don't own
						if (auto b = DecodeNpcBatch(d, n); b && (b->space == 0 || g_mySpace == 0 || b->space == g_mySpace)) {
							npcs::OnBatch(*b);
						}
						break;
					case MsgType::kPose:
						if (auto p = DecodePose(d, n)) {
							std::scoped_lock l(g_remoteLock);
							if (g_departed.count(p->playerId)) {
								++lateAfterLeave;  // in flight when they left: drop it
								break;
							}
							g_remote[p->playerId].Push(*p, NowSeconds());
							g_remoteAt[p->playerId] = NowSeconds();
							++rxSinceReport;
						}
						break;
					default:
						break;
					}
				};

				if (early) {
					cb.onConnect(early);  // the invite's direct probe already connected
				}
				for (;;) {
					if (g_leave) {  // (r847) on purpose: goodbye, and no reconnect
						const PeerHandle peer = server;
						g_host = nullptr;  // (Shutdown has nothing left to say)
						if (host && peer) {
							host->Disconnect(peer);
							host->Flush();
						}
						cb.onDisconnect(peer);  // (the session's state goes, as on a lost connection)
						quests::OnWelcome(false);  // (this game runs its own quests again)
						g_enabled = false;
						g_left = true;  // last: npcs::Update releases what our hold restrained
						logger::info("net: left co-op on purpose: single player until the game restarts");
						return 0;
					}
					if (host) {
						host->Service(cb, 2);
					} else {
						std::this_thread::sleep_for(std::chrono::milliseconds(2));
					}
					const auto now = std::chrono::steady_clock::now();
					if (!server && now - attemptStarted > std::chrono::seconds(5)) {  // not connected: try again
						attemptStarted = now;
						// An invite join starts over (the relay session may have expired); session resumes us.
						if (auto [fresh, freshEarly] = open(); fresh) {
							g_host = fresh.get();
							host = std::move(fresh);
							logger::info("net: reconnecting");
							if (freshEarly) {
								cb.onConnect(freshEarly);
							}
						}
					}
					if (gates::Get().delivery) {
						double playback = 0.0;
						Synced(&playback);
						if (tickHeld.Size()) {  // what is due by now, in order (an expired one, 30 s, is counted by the holder)
							tickHeld.Drain(playback, NowSeconds(), 256, [&](std::uint64_t, ModEvent& m) {
								dispatchMod(m);
								return sk::net::delivery::Try::kApplied;
							});
						}
						if (myId && server && NowSeconds() >= nextSync) {  // clock pings: unreliable (a resent ping would lie about the rtt)
							{
								std::scoped_lock sl(g_syncLock);
								nextSync = NowSeconds() + g_sync.PingInterval();
							}
							host->Send(server, Channel::kPoses, Encode(TimeSync{ static_cast<std::uint64_t>(NowSeconds() * 1e6), 0 }));
						}
					}
					if (!gates::Get().delivery && gates::Get().serverTick && myId && server && NowSeconds() >= nextSync) {
						// (round 447) the one clock's pings with Delivery off (with it on, its pings above serve both): unreliable, as above
						{
							std::scoped_lock sl(g_syncLock);
							nextSync = NowSeconds() + g_tick.PingInterval();
						}
						host->Send(server, Channel::kPoses, Encode(TimeSync{ static_cast<std::uint64_t>(NowSeconds() * 1e6), 0 }));
					}
					if (myId && server && now >= nextPose) {
						nextPose = now + std::chrono::microseconds(22222);  // 45 Hz
						if (g_sampleReady.exchange(false)) {
							Pose p;
							{
								std::scoped_lock l(g_sampleLock);
								p = g_sample;
							}
							if (p.tick > lastPoseTick || p.tick + 45 < lastPoseTick) {  // stamped when sampled (SampleLocal's task below); a jump back is a new timeline
								lastPoseTick = p.tick;
								host->Send(server, Channel::kPoses, Encode(p));
							}
						}
						++tick;
						{
							std::scoped_lock l(g_npcOutLock);
							for (auto& b : g_npcOut) {
								host->Send(server, Channel::kWorld, Encode(b));
							}
							g_npcOut.clear();
							for (auto& m : g_reliableOut) {
								host->Send(server, Channel::kReliable, m);
							}
							if (gates::Get().delivery) {  // (kept for a resume: only what actually went out)
								const double t = NowSeconds();
								for (auto& m : g_reliableOut) {
									g_sentRing.emplace_back(t, std::move(m));
								}
								while (!g_sentRing.empty() && (t - g_sentRing.front().first > kSentWindow || g_sentRing.size() > 1024)) {
									g_sentRing.pop_front();
								}
							}
							g_reliableOut.clear();
						}
						// The samples read actors' positions, angles, states and the VR nodes: on the main thread, at the frame's end
						// (SKSE VR ran these AddTasks on a BSJobs worker, reading while the main thread moved them). Only the newest of
						// each waits; a paused game (no frame) samples from a UI task after 150 ms (MainQueue.h).
						if (tick % 3 == 0) {  // 15 Hz world reports (every client; the server arbitrates)
							mainthread::PostLatest("net.npcs::Sample", mainthread::Kind::kRead, [host = IsHost()] {
								auto batches = npcs::Sample(ClockTick(), host);
								if (!batches.empty()) {
									std::scoped_lock l(g_npcOutLock);
									for (auto& b : batches) {
										g_npcOut.push_back(std::move(b));
									}
								}
							});
						}
						mainthread::PostLatest("net.SampleLocal", mainthread::Kind::kRead, [] {
							Pose s = SampleLocal();
							s.tick = ClockTick();
							g_mySpace = s.space;
							std::scoped_lock l(g_sampleLock);
							g_sample = s;
							g_sampleReady = true;
						});
					}
					// (Replicas are driven per game frame from frame::Install's hook, not from here.)
					if (now >= nextReport) {
						nextReport = now + std::chrono::seconds(5);
						std::scoped_lock l(g_remoteLock);
						for (auto& [id, buf] : g_remote) {
							if (buf.Empty()) {
								continue;
							}
							const auto& p = buf.Newest();
							logger::info("net: {} (#{}) at ({:.0f},{:.0f},{:.0f}) hmd z={:.2f}m",
								g_names.contains(id) ? g_names[id] : "?", id, p.rootPos.x, p.rootPos.y, p.rootPos.z, p.hmd.pos.z);
						}
						logger::info("net: {} poses/s received, rtt {} ms, {} late poses from departed players dropped", rxSinceReport / 5,
							server ? host->RoundTripMs(server) : 0, lateAfterLeave);
						if (gates::Get().delivery) {
							std::scoped_lock sl(g_syncLock);
							logger::info("net: delivery: clock {} (offset {:.4f} s, best rtt {:.1f} ms, {} steps); held to their tick {} ({} now, {} clamped); "
							             "unstamped {}; replays {} news, {} twins skipped; resent {}",
								g_sync.Synced() ? "synced" : "not synced", g_sync.Offset(), g_sync.BestRtt() * 1000.0, g_sync.Steps(), g_dstats.held, tickHeld.Size(),
								g_dstats.clamped, g_dstats.notStamped, g_dstats.news, g_dstats.twins, g_dstats.resent);
						}
						Pose me;
						{
							std::scoped_lock sl(g_sampleLock);
							me = g_sample;
						}
						// Local tracking diagnostic: if these never change while you move, tracking isn't reaching the game.
						const auto fwd = Rotate(me.hmd.rot, { 0.0f, 1.0f, 0.0f });  // must match heading (sin, cos) when looking ahead
						logger::info("me: hmd=({:.2f},{:.2f},{:.2f}) L=({:.2f},{:.2f},{:.2f}) R=({:.2f},{:.2f},{:.2f}) root=({:.0f},{:.0f},{:.0f}) yaw={:.2f} (sin,cos)=({:.2f},{:.2f}) hmdFwd=({:.2f},{:.2f},{:.2f})",
							me.hmd.pos.x, me.hmd.pos.y, me.hmd.pos.z, me.left.pos.x, me.left.pos.y, me.left.pos.z,
							me.right.pos.x, me.right.pos.y, me.right.pos.z, me.rootPos.x, me.rootPos.y, me.rootPos.z,
							me.rootYaw, std::sin(me.rootYaw), std::cos(me.rootYaw), fwd.x, fwd.y, fwd.z);
						rxSinceReport = 0;
					}
				}
			} catch (const std::exception& e) {
				logger::error("net: thread stopped: {}", e.what());
			}
			return 0;
		}
	}

	bool Enabled() { return g_enabled; }
	bool Left() { return g_left; }

	void LeaveIfTurnedOff()
	{
		if (g_enabled && !LoadConfig().enabled) {
			g_leave = true;
		}
	}

	void Start()
	{
		const Config cfg = LoadConfig();
		g_enabled = cfg.enabled;
		if (!cfg.enabled) {
			logger::info("net: disabled (set [Net] Enabled=1 in ShieldKin.ini)");
			return;
		}
		if (const auto h = CreateThread(nullptr, 0, NetThread, new Config(cfg), 0, nullptr)) {
			CloseHandle(h);
		}
	}

	std::size_t PlayerCount()
	{
		std::scoped_lock l(g_remoteLock);
		return MyId() ? g_names.size() + 1 : 0;
	}

	float MyHeading()
	{
		Pose me;
		{
			std::scoped_lock sl(g_sampleLock);
			me = g_sample;
		}
		const auto fwd = sk::net::Rotate(me.hmd.rot, { 0.0f, 1.0f, 0.0f });
		return std::atan2(fwd.x, fwd.y);
	}

	std::string MyName()
	{
		return LoadConfig().name;
	}

	std::uint16_t IdOf(std::string_view a_name)
	{
		std::scoped_lock l(g_remoteLock);
		for (auto& [id, name] : g_names) {
			if (name == a_name) {
				return id;
			}
		}
		return 0;
	}

	std::string NameOf(std::uint16_t a_id)
	{
		std::scoped_lock l(g_remoteLock);
		const auto it = g_names.find(a_id);
		return it != g_names.end() ? it->second : std::string{};
	}

	std::uint16_t MyId() { return g_myId; }
	std::uint32_t Joins() { return g_joins; }
	std::uint32_t Sessions() { return g_sessions; }

	bool IsWorldHost() { return IsHost(); }

	bool ServerTickSeconds(double* a_secs)
	{
		std::scoped_lock l(g_syncLock);
		const bool       synced = gates::Get().serverTick && g_tick.Synced();
		if (a_secs) {
			*a_secs = synced ? g_tick.ServerSeconds(NowSeconds()) : 0.0;
		}
		return synced;
	}

	void SetServerTimeScale(double a_scale)
	{
		std::scoped_lock l(g_syncLock);
		g_tick.SetScale(a_scale);
	}

	double ServerTimeScale()
	{
		std::scoped_lock l(g_syncLock);
		return g_tick.Scale();
	}

	std::uint16_t HostId() { return g_hostId; }

	void SendReliable(std::vector<std::uint8_t> a_bytes)
	{
		if (gates::Get().delivery && PeekType(a_bytes.data(), a_bytes.size()) == MsgType::kModEvent) {
			// stamped with the server tick it happened at and our own sequence number (docs/design/delivery.md "Stamps")
			if (auto m = DecodeModEvent(a_bytes.data(), a_bytes.size()); m && m->tick == 0) {
				std::scoped_lock sl(g_syncLock);
				if (g_sync.Synced()) {
					m->tick = g_sync.Tick(NowSeconds());
					m->seq = ++g_mySeq;
					a_bytes = Encode(*m);
				}
			}
		}
		std::scoped_lock l(g_npcOutLock);
		g_reliableOut.push_back(std::move(a_bytes));
	}

	void Shutdown()
	{
		auto* host = g_host.load();
		const PeerHandle server = g_server.load();
		if (!host || !server) {
			return;
		}
		host->Disconnect(server);
		host->Flush();  // the disconnect goes out now; the server announces our departure immediately
	}

	std::vector<Seen> LastSeen()
	{
		const double      now = NowSeconds();
		std::scoped_lock  l(g_remoteLock);
		std::vector<Seen> out;
		for (auto& [id, buf] : g_remote) {
			if (!buf.Empty()) {
				const auto at = g_remoteAt.find(id);
				out.push_back({ id, buf.Newest().space, buf.Newest().rootPos, at != g_remoteAt.end() ? now - at->second : 0.0 });
			}
		}
		return out;
	}

	std::vector<Sampled> RemoteReplicas()
	{
		const double         now = NowSeconds();
		std::scoped_lock     l(g_remoteLock);
		std::vector<Sampled> out;
		const std::uint32_t  mine = g_mySpace;
		for (auto& [id, buf] : g_remote) {
			// Only players in our space get a body here (the server filters too; this covers the
			// moment either of us changes space).
			if (!buf.Empty() && (mine == 0 || buf.Newest().space == 0 || buf.Newest().space == mine)) {
				out.push_back(buf.Sample(now));
				out.back().pose.playerId = id;
			}
		}
		return out;
	}
}
