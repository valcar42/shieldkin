#pragma once
// Shield-Kin wire protocol. Little-endian, versioned, transport-agnostic.
// Every feature (ours and other mods') travels as one of these messages; mods use ModEvent.

#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <optional>
#include <string>
#include <string_view>
#include <type_traits>
#include <vector>

namespace sk::net
{
	inline constexpr std::uint16_t kProtocolVersion = 10;  // 10: party votes (+ world state, which older games just don't send); 9: engine commands (server-run quests); 8: lobby (server info, passwords); 7: session resume
	inline constexpr std::uint16_t kBroadcast = 0xFFFF;

	enum class Channel : std::uint8_t
	{
		kReliable = 0,  // ordered, reliable: session, events, state
		kPoses = 1,     // unreliable: avatar poses
		kWorld = 2,     // unreliable: authority snapshots of world actors (NPC batches)
		kCount
	};

	enum class MsgType : std::uint16_t
	{
		kHello = 1,       // client -> server
		kWelcome = 2,     // server -> client
		kPeerJoined = 3,  // server -> all
		kPeerLeft = 4,    // server -> all
		kReject = 5,      // server -> client
		kHost = 6,        // server -> all: who is the world host (NPC/quest authority) now
		kPose = 10,       // client -> server -> others
		kNpcBatch = 12,   // any client -> server -> others: only the owner's entries are relayed
		kNpcOwned = 13,   // server -> client: you now own these actors (release replicas at once)
		kSpawn = 14,      // authority -> server -> all (+ late joiners): a runtime-spawned actor, by NetId
		kDespawn = 15,    // authority -> server -> all
		kQuestStage = 16, // story authority -> server (ledger) -> all (+ late joiners); others' are dropped
		kEngineCmd = 17,  // server -> client(s): carry out what a quest script asked of the engine (PLAN M1)
		kVoteOpen = 18,   // server -> party: a vote (or a tie-breaker round) is open; client -> server: propose one
		kVoteBallot = 19, // client -> server: my ranking so far, and whether I've locked in
		kModEvent = 20,   // any -> server -> target(s)
		kBye = 21,        // client -> server: leaving on purpose (no reconnect grace period)
		kInfoRequest = 22,  // browser -> server, instead of Hello (or as a LAN broadcast datagram): what are you?
		kServerInfo = 23,   // server -> browser: name, campaign, players, password; the browser then disconnects
		// Rendezvous (PLAN 6.31): plain UDP datagrams, prefixed with kRawMagic, sent from the game port
		// itself so the rendezvous sees that port's public (NAT) address.
		kRvRegister = 24,    // server -> rendezvous, every few seconds: what I am; keep (or give me) my invite code
		kRvRegistered = 25,  // rendezvous -> server: your invite code and the public address you were seen at
		kRvListRequest = 26, // browser -> rendezvous: a page of the public server list
		kRvList = 27,        // rendezvous -> browser
		kRvResolve = 28,     // client -> rendezvous: where is invite code X?
		kRvResolved = 29,    // rendezvous -> client
		kRvIntroduce = 30,   // rendezvous -> server: a client is coming from this public address; punch towards it
		kRvPunch = 31,       // server <-> client: opens each side's NAT for the other (content ignored)
		// Relay (symmetric NAT, where punching can't work): the rendezvous forwards the game's datagrams.
		kRvRelayRequest = 32,  // client -> rendezvous: relay me to invite code X
		kRvRelayed = 33,       // rendezvous -> client: connect to this relay port (or why not)
		kRvRelayOpen = 34,     // rendezvous -> server: punch towards this relay port; a client is coming through it
		kVoteStatus = 35,      // server -> party: time left and who has locked in (once a second while open)
		kVoteResult = 36,      // server -> party: the decision
		kLoadOrder = 37,       // server -> client at join: the plugins its form ids are numbered by (cross-play mapping)
		kAppearance = 38,      // client -> server -> others (+ late joiners): how a player's character looks (M1)
		kDecisions = 39,       // server -> client at join: story choices the party votes on (their fragments wait)
		kWorldWatch = 40,      // server -> all (+ late joiners): references the story has touched, for kWorldState
		kWorldState = 41,      // client -> server every 1.5 s: the story's state in this game's world (divergence)
		kTimeSync = 42,        // client -> server -> that client: a clock ping and its answer (sk/net/Timeline.h)
		kBody = 43,            // server -> clients: the body stream (server-rs/sk-sim/src/bodies.rs): u8 kind (1 pose, 2 rest, 3 sync, 4 end, 5 skel), then its payload
	};

	enum class Runtime : std::uint8_t
	{
		kVR = 0,
		kSE = 1,
		kAE = 2,
		kBot = 3
	};

	struct Vec3
	{
		float x{}, y{}, z{};
	};

	struct Quat
	{
		float x{}, y{}, z{}, w{ 1.0f };
	};

	struct Transform
	{
		Vec3 pos;  // metres, relative to the avatar root (hmd/hands) or world (root)
		Quat rot;
	};

	// ---- byte buffer -------------------------------------------------------------------------

	class Writer
	{
	public:
		template <class T>
		void put(T a_value)
		{
			static_assert(std::is_trivially_copyable_v<T>);
			const auto* p = reinterpret_cast<const std::uint8_t*>(&a_value);
			_buf.insert(_buf.end(), p, p + sizeof(T));
		}

		void str(std::string_view a_s)
		{
			put(static_cast<std::uint16_t>(a_s.size()));
			_buf.insert(_buf.end(), a_s.begin(), a_s.end());
		}

		[[nodiscard]] const std::vector<std::uint8_t>& data() const { return _buf; }

	private:
		std::vector<std::uint8_t> _buf;
	};

	class Reader
	{
	public:
		Reader(const std::uint8_t* a_data, std::size_t a_size) :
			_p(a_data), _end(a_data + a_size) {}

		template <class T>
		bool get(T& a_out)
		{
			if (static_cast<std::size_t>(_end - _p) < sizeof(T)) {
				return _ok = false;
			}
			std::memcpy(&a_out, _p, sizeof(T));
			_p += sizeof(T);
			return true;
		}

		bool str(std::string& a_out)
		{
			std::uint16_t n{};
			if (!get(n) || static_cast<std::size_t>(_end - _p) < n) {
				return _ok = false;
			}
			a_out.assign(reinterpret_cast<const char*>(_p), n);
			_p += n;
			return true;
		}

		[[nodiscard]] bool ok() const { return _ok; }

	private:
		const std::uint8_t* _p;
		const std::uint8_t* _end;
		bool                _ok{ true };
	};

	// ---- quantisation ------------------------------------------------------------------------

	// Smallest-three quaternion packing: 2 bits index of the largest component, 3 x 10 bits.
	inline std::uint32_t PackQuat(Quat a_q)
	{
		float c[4]{ a_q.x, a_q.y, a_q.z, a_q.w };
		int   largest = 0;
		for (int i = 1; i < 4; ++i) {
			if (std::fabs(c[i]) > std::fabs(c[largest])) {
				largest = i;
			}
		}
		const float sign = c[largest] < 0.0f ? -1.0f : 1.0f;
		constexpr float kRange = 0.70710678f;  // smallest three lie in [-1/sqrt2, 1/sqrt2]
		std::uint32_t packed = static_cast<std::uint32_t>(largest) << 30;
		int shift = 20;
		for (int i = 0; i < 4; ++i) {
			if (i == largest) {
				continue;
			}
			const float v = std::clamp(c[i] * sign / kRange, -1.0f, 1.0f);
			const auto  q = static_cast<std::uint32_t>(std::lround((v * 0.5f + 0.5f) * 1023.0f));
			packed |= q << shift;
			shift -= 10;
		}
		return packed;
	}

	inline Quat UnpackQuat(std::uint32_t a_packed)
	{
		constexpr float kRange = 0.70710678f;
		const int largest = static_cast<int>(a_packed >> 30);
		float c[4]{};
		float sum = 0.0f;
		int   shift = 20;
		for (int i = 0; i < 4; ++i) {
			if (i == largest) {
				continue;
			}
			const float v = (static_cast<float>((a_packed >> shift) & 1023u) / 1023.0f - 0.5f) * 2.0f * kRange;
			c[i] = v;
			sum += v * v;
			shift -= 10;
		}
		c[largest] = std::sqrt((std::max)(0.0f, 1.0f - sum));
		return { c[0], c[1], c[2], c[3] };
	}

	inline std::int16_t PackMillimetres(float a_metres)
	{
		return static_cast<std::int16_t>(std::clamp(std::lround(a_metres * 1000.0f), -32767L, 32767L));
	}

	inline float UnpackMillimetres(std::int16_t a_mm) { return static_cast<float>(a_mm) / 1000.0f; }

	// ---- messages ----------------------------------------------------------------------------

	struct Hello
	{
		std::uint16_t protocol{ kProtocolVersion };
		std::string   build;  // exact build id; mismatches are rejected with a clear message
		std::string   name;
		Runtime       runtime{ Runtime::kVR };
		bool          requestHost{ true };  // willing to be the world host (co-op: the campaign owner)
		bool          observer{ false };    // dev tools: receive everything (granted only by --allow-observers servers)
		std::uint64_t resume{ 0 };          // session token from an earlier Welcome: come back as the same player
		std::string   password;             // the server's password, if it has one (lobby)
	};

	// LAN discovery: one well-known UDP port (plain datagrams: an InfoRequest in, a ServerInfo out, which
	// names the game port). Fixed rather than game port + 1, so servers on neighbouring ports can't collide.
	inline constexpr std::uint16_t kLanPort = 7776;

	// Rendezvous datagrams start with this, so the game port can tell them from ENet's own packets.
	inline constexpr std::uint8_t kRawMagic[4]{ 'S', 'K', 'R', 'V' };
	inline constexpr std::uint16_t kRendezvousPort = 7700;

	// What a server browser shows before joining.
	struct ServerInfo
	{
		std::uint16_t protocol{ kProtocolVersion };
		std::string   build;
		std::string   name;      // the server's name (--name)
		std::string   campaign;  // the campaign it runs (--campaign), empty for none
		std::uint16_t players{ 0 }, maxPlayers{ 0 };
		bool          password{ false };
		std::uint16_t gamePort{ 0 };  // where to connect (LAN replies come from the discovery port)
	};

	struct RvRegister
	{
		ServerInfo    info;
		bool          listed{ false };  // in the public list; otherwise reachable by invite code only
		std::string   code;             // the code I was given before (kept while the token matches)
		std::uint64_t token{ 0 };       // proves it's me: the rendezvous issued it with the code
	};

	struct RvRegistered
	{
		std::string   code;
		std::uint64_t token{ 0 };
		std::string   publicAddress;  // as the rendezvous saw the game port (NAT mapping)
		std::uint16_t publicPort{ 0 };
	};

	struct RvServer  // a server as the rendezvous knows it
	{
		ServerInfo    info;
		std::string   address;  // public address and port to connect to
		std::uint16_t port{ 0 };
	};

	struct RvList
	{
		std::uint16_t        page{ 0 }, pages{ 0 };
		std::vector<RvServer> servers;
	};

	struct RvResolved
	{
		bool     found{ false };
		RvServer server;
	};

	struct PeerInfo
	{
		std::uint16_t id{};
		std::string   name;
		Runtime       runtime{};
	};

	struct Welcome
	{
		std::uint16_t         yourId{};
		std::vector<PeerInfo> peers;
		std::uint64_t         session{ 0 };   // keep it: Hello.resume after a drop restores this identity
		bool                  resumed{ false };
		bool                  serverRunsQuests{ false };  // the server runs quest scripts: don't run their stage fragments here
	};

	struct Reject
	{
		std::string reason;
	};

	// One avatar sample: world root (position + yaw) and head/hands relative to it.
	struct Pose
	{
		std::uint16_t                 playerId{};
		std::uint32_t                 tick{};
		std::uint32_t                 space{};  // worldspace form id (exterior) or cell form id (interior); 0 = unknown
		Vec3                          rootPos;  // world units (Skyrim units, ~1.43 cm)
		float                         rootYaw{};
		Transform                     hmd, left, right;
		std::array<std::uint8_t, 10> fingers{};  // curl 0..255: L thumb..pinky, R thumb..pinky
	};

	struct HostInfo
	{
		std::uint16_t hostId{};  // 0 = no host (NPCs run locally everywhere)
	};

	// One world actor as simulated by its authority. Only load-order refs (formId < 0xFF000000)
	// are sent: they exist identically on every client, so nothing is spawned to replicate them.
	enum NpcFlags : std::uint8_t
	{
		kNpcDead = 1 << 0,
		kNpcCombat = 1 << 1,
		kNpcWeaponDrawn = 1 << 2,
		kNpcSneaking = 1 << 3,
		kNpcAttacking = 1 << 4,  // melee swing in progress (rising edge plays an attack on replicas)
		kNpcBow = 1 << 5,        // bow drawn/released
		kNpcCasting = 1 << 6,    // a spell is being cast
		// Toggles at each new action start (attack, bow, cast) at the authority (docs/design/delivery.md: an event repeated on the
		// stream): a receiver plays one action per change, so a back-to-back swing whose kNpcAttacking never fell still plays, and a
		// lost snapshot loses nothing while a later one arrives. ([Experimental] NpcEdges)
		kNpcAction = 1 << 7,
	};

	// Runtime-spawned actors (battles, DM summons, mod PlaceAtMe) have no load-order form id, so the
	// spawner gives them a NetId: 0xFE000000 | creator player id << 16 | counter. That range never
	// collides with load-order ids (< 0xFF000000) or the engine's dynamic ids (0xFF......), so an
	// NpcState.formId at or above kNetIdBase is a NetId.
	inline constexpr std::uint32_t kNetIdBase = 0xFE000000;
	inline constexpr bool          IsNetId(std::uint32_t a_id) { return a_id >= kNetIdBase && a_id < 0xFF000000; }
	inline constexpr std::uint32_t MakeNetId(std::uint16_t a_player, std::uint16_t a_counter)
	{
		return kNetIdBase | (static_cast<std::uint32_t>(a_player & 0xFF) << 16) | a_counter;
	}

	struct Spawn
	{
		std::uint32_t              netId{};
		std::uint32_t              base{};   // load-order NPC_ record to place
		std::uint32_t              space{};
		Vec3                       pos;
		float                      yaw{};
		std::vector<std::uint32_t> items;    // equipped kit (armour, weapons), so replicas look identical
	};

	struct Despawn
	{
		std::uint32_t netId{};
	};

	// A quest instance advanced on its story authority (docs/design/shared-story.md). Clients mirror
	// it; they never run the stage's scripts themselves. seq makes application idempotent.
	struct QuestStage
	{
		std::uint32_t quest{};  // load-order quest form id
		std::uint16_t stage{};
		std::uint32_t seq{};    // authority's monotonically increasing change number
	};

	struct NpcState
	{
		std::uint32_t formId{};
		Vec3          pos;  // world units
		float         yaw{};
		std::uint8_t  flags{};
		std::uint32_t furniture{};  // load-order furniture ref the actor is using (sitting, working), 0 = none
	};

	struct NpcBatch
	{
		std::uint32_t         tick{};  // authority's 45 Hz tick (same clock as its poses)
		std::uint32_t         space{};  // the reporter's space (see Pose::space)
		std::vector<NpcState> npcs;
	};

	struct NpcOwned
	{
		std::vector<std::uint32_t> formIds;
	};

	// Generic namespaced event: the Net SDK's transport for mods (Papyrus/C++/manifests).
	struct ModEvent
	{
		std::uint16_t sender{};
		std::uint16_t target{ kBroadcast };
		std::string   ns;    // e.g. "shieldkin.party", "MyFollowerMod"
		std::string   name;  // e.g. "ping"
		std::string   payload;
		// Optional stamp (docs/design/delivery.md "The timeline"): the server tick it happened at and the sender's own sequence
		// number. Sent after the payload only when tick != 0; a message without it decodes as unstamped (0, 0).
		std::uint32_t tick{ 0 };
		std::uint32_t seq{ 0 };
	};

	// Clock sync (NTP-style, ~1 Hz; sk/net/Timeline.h): the game sends its own send time, the server answers with it and its own
	// time (seconds since it started, as microseconds).
	struct TimeSync
	{
		std::uint64_t clientSent{};  // the game's clock when it asked (microseconds, its own epoch), echoed back
		std::uint64_t serverTime{};  // the server's clock when it answered (microseconds since it started); 0 in a request
		// (round 447) bytes 18..26 of an answer: the server's one-clock tick (server-rs tickclock.rs, 54 Hz) when it answered
		// (sk/net/ServerTick.h). An old server's answer has none (hasTick false); an old game ignores it. Never sent in a request.
		std::uint64_t serverTick{};
		bool          hasTick{ false };
	};

	// What a quest script running on the server asks of the engine: the Papyrus native to call, on which
	// object, with which arguments. The client calls the same native in its own game, so the engine's own
	// implementation runs. Objects carry their Papyrus type, which the native's signature needs.
	struct CmdArg
	{
		enum class Kind : std::uint8_t { kNone = 0, kInt, kFloat, kBool, kString, kForm };
		Kind          kind{};
		std::int32_t  i{};
		float         f{};
		std::uint32_t form{};
		std::string   str;  // kString: the text; kForm: the Papyrus type (e.g. "ObjectReference", "Idle")
	};

	struct EngineCmd
	{
		std::uint32_t        seq{};     // the server's command counter (ordering, dedup on resume)
		std::uint32_t        quest{};   // the quest whose script asked (0: unknown, e.g. a timer)
		std::string          native;    // "Class.Method", e.g. "Actor.SetVehicle", "Game.DisablePlayerControls"
		std::uint32_t        target{};  // the object it's called on (0: a global native); 0x14 = your player
		std::int16_t         alias{ -1 };  // on a quest alias: the alias id (target is the quest)
		std::vector<CmdArg>  args;
	};

	// Party votes (PLAN M1 criterion 10): ranked ballots, lock-in, a countdown; instant runoff, a tie-breaker
	// round, the dice. The last option is always "Roll the dice".
	struct VoteOpen
	{
		std::uint32_t              id{};       // 0 in a proposal (the server assigns it)
		std::string                question;
		std::vector<std::string>   options;    // every option, the dice last
		std::vector<std::uint8_t>  candidates; // the ones in this round (all, or the tied ones in a tie-breaker)
		float                      seconds{};  // left in this round
		bool                       tiebreak{};
		bool                       longVote{}; // proposal: 60 s instead of 30 s
	};

	struct VoteBallot
	{
		std::uint32_t             id{};
		std::vector<std::uint8_t> ranking;  // option indices, best first
		bool                      locked{};
	};

	struct VoteStatus
	{
		std::uint32_t              id{};
		float                      seconds{};
		std::vector<std::uint16_t> locked;  // player ids that have locked in
		std::uint16_t              voters{};
	};

	struct VoteResult
	{
		std::uint32_t id{};
		std::uint8_t  option{};  // the decision (an index into the options, never the dice)
		bool          byDice{};
		std::string   summary;   // the count, round by round, for everyone to see
	};

	// The server's load order: a form id's high byte is an index into it. Each game maps those indices to
	// its own by plugin name (VR and SE/AE load different masters after the DLCs).
	struct LoadOrder
	{
		std::vector<std::string> plugins;
	};

	// A player's character as made in character creation (M1 criterion 4): what another game needs to give
	// that player's avatar the same face and body. Forms in the sender's numbering until the server maps them.
	struct Appearance
	{
		std::uint16_t              player{};       // stamped by the server
		std::uint32_t              race{};
		bool                       female{};
		float                      weight{};
		float                      height{ 1.0f };
		std::uint32_t              hairColor{};    // BGSColorForm
		std::uint32_t              faceDetails{};  // BGSTextureSet
		std::uint32_t              skinColor{};    // RGBA
		std::vector<std::uint32_t> headParts;
		std::vector<float>         morphs;         // FaceData morphs
		std::vector<std::int32_t>  presets;        // FaceData parts (nose, brows, eyes, lips presets)
	};

	// Story choices the party votes on: each option's stage fragment, which no game runs until the server
	// has set that stage (the vote's outcome).
	struct Decisions
	{
		struct Fragment
		{
			std::uint32_t quest{};
			std::uint16_t stage{};
			std::string   function;  // e.g. "Fragment_21"
		};
		std::vector<Fragment> fragments;
	};

	// Divergence detection: one game's world quietly differing from the world host's (a wall open only where the
	// dragon really perched, a door shut in one game) used to show only when a bot got stuck minutes later. The server
	// tells every game which references the story has touched; each game reports them, the doors and activators near
	// its player, the running quests' stages and its player's controls; the server compares each with the host's.
	struct WorldWatch
	{
		std::vector<std::uint32_t> refs;  // server numbering; added to what the games already watch
	};

	inline constexpr float kWorldStep = 8.0f;  // positions in kWorldState: units of 8 game units (+-262k)

	inline std::int16_t PackWorld(float a_units)
	{
		return static_cast<std::int16_t>(std::clamp(std::lround(a_units / kWorldStep), -32767L, 32767L));
	}

	struct WorldRef
	{
		enum Flag : std::uint8_t
		{
			kDisabled = 1 << 0,
			kDestroyed = 1 << 1,
			kDead = 1 << 2,
			kLoaded = 1 << 3,  // its 3D is loaded here (open state and pose are only read then)
			kActor = 1 << 4,
			kLocked = 1 << 5,
			kTrigger = 1 << 6,  // a trigger volume: it fires, and a set-stage one disables itself, where a player or NPC walks in
		};
		std::uint32_t form{};       // server numbering
		std::uint8_t  flags{};
		std::uint8_t  open{};       // BGSOpenCloseForm's state (0: none, 1 open, 2 opening, 3 closed, 4 closing)
		std::uint32_t pose{};       // hash of its 3D's node transforms once they've stopped changing (0: none, or moving)
		std::uint32_t furniture{};  // an actor's furniture (server numbering; 0: none)
		std::int16_t  pos[3]{};     // PackWorld
		std::string   name;         // its display name, sent the first time this game reports it
	};

	struct WorldState
	{
		enum Controls : std::uint8_t
		{
			kMove = 1 << 0,
			kLook = 1 << 1,
			kFight = 1 << 2,
			kActivate = 1 << 3,
			kJump = 1 << 4,
			kSneak = 1 << 5,
			kMenu = 1 << 6,
			kPov = 1 << 7,
		};
		std::uint32_t                                        seq{};
		std::uint32_t                                        space{};  // see Pose::space
		std::vector<WorldRef>                                refs;
		std::vector<std::pair<std::uint32_t, std::uint16_t>> quests;  // running quests' stages (server numbering)
		std::uint8_t                                         controls{};
		bool                                                 essential{};
		float                                                health{};  // of the maximum
	};

	// ---- encode / decode ---------------------------------------------------------------------

	namespace detail
	{
		inline void PutRel(Writer& w, const Transform& t)
		{
			w.put(PackMillimetres(t.pos.x));
			w.put(PackMillimetres(t.pos.y));
			w.put(PackMillimetres(t.pos.z));
			w.put(PackQuat(t.rot));
		}

		inline bool GetRel(Reader& r, Transform& t)
		{
			std::int16_t  x{}, y{}, z{};
			std::uint32_t q{};
			if (!(r.get(x) && r.get(y) && r.get(z) && r.get(q))) {
				return false;
			}
			t.pos = { UnpackMillimetres(x), UnpackMillimetres(y), UnpackMillimetres(z) };
			t.rot = UnpackQuat(q);
			return true;
		}
	}

	inline std::vector<std::uint8_t> Encode(const Hello& m)
	{
		Writer w;
		w.put(MsgType::kHello);
		w.put(m.protocol);
		w.str(m.build);
		w.str(m.name);
		w.put(m.runtime);
		w.put(static_cast<std::uint8_t>(m.requestHost));
		w.put(static_cast<std::uint8_t>(m.observer));
		w.put(m.resume);
		w.str(m.password);
		return w.data();
	}

	inline std::vector<std::uint8_t> EncodeInfoRequest()
	{
		Writer w;
		w.put(MsgType::kInfoRequest);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const ServerInfo& m)
	{
		Writer w;
		w.put(MsgType::kServerInfo);
		w.put(m.protocol);
		w.str(m.build);
		w.str(m.name);
		w.str(m.campaign);
		w.put(m.players);
		w.put(m.maxPlayers);
		w.put(static_cast<std::uint8_t>(m.password));
		w.put(m.gamePort);
		return w.data();
	}

	namespace detail
	{
		inline Writer Raw(MsgType a_t)
		{
			Writer w;
			w.put(std::array<std::uint8_t, sizeof kRawMagic>{ kRawMagic[0], kRawMagic[1], kRawMagic[2], kRawMagic[3] });
			w.put(a_t);
			return w;
		}

		inline void PutInfo(Writer& w, const ServerInfo& m)
		{
			w.put(m.protocol);
			w.str(m.build);
			w.str(m.name);
			w.str(m.campaign);
			w.put(m.players);
			w.put(m.maxPlayers);
			w.put(static_cast<std::uint8_t>(m.password));
			w.put(m.gamePort);
		}

		inline bool GetInfo(Reader& r, ServerInfo& m)
		{
			std::uint8_t pw{ 0 };
			if (r.get(m.protocol) && r.str(m.build) && r.str(m.name) && r.str(m.campaign) && r.get(m.players) && r.get(m.maxPlayers) &&
				r.get(pw) && r.get(m.gamePort)) {
				m.password = pw != 0;
				return true;
			}
			return false;
		}

		inline void PutServer(Writer& w, const RvServer& m)
		{
			PutInfo(w, m.info);
			w.str(m.address);
			w.put(m.port);
		}

		inline bool GetServer(Reader& r, RvServer& m) { return GetInfo(r, m.info) && r.str(m.address) && r.get(m.port); }
	}

	// The message type of a rendezvous datagram (after kRawMagic), or nullopt for anything else.
	inline std::optional<MsgType> PeekRaw(const std::uint8_t* d, std::size_t n)
	{
		if (n < sizeof kRawMagic + sizeof(MsgType) || std::memcmp(d, kRawMagic, sizeof kRawMagic) != 0) {
			return std::nullopt;
		}
		MsgType t{};
		std::memcpy(&t, d + sizeof kRawMagic, sizeof t);
		return t;
	}

	inline std::vector<std::uint8_t> Encode(const RvRegister& m)
	{
		auto w = detail::Raw(MsgType::kRvRegister);
		detail::PutInfo(w, m.info);
		w.put(static_cast<std::uint8_t>(m.listed));
		w.str(m.code);
		w.put(m.token);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const RvRegistered& m)
	{
		auto w = detail::Raw(MsgType::kRvRegistered);
		w.str(m.code);
		w.put(m.token);
		w.str(m.publicAddress);
		w.put(m.publicPort);
		return w.data();
	}

	inline std::vector<std::uint8_t> EncodeRvListRequest(std::uint16_t a_page)
	{
		auto w = detail::Raw(MsgType::kRvListRequest);
		w.put(a_page);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const RvList& m)
	{
		auto w = detail::Raw(MsgType::kRvList);
		w.put(m.page);
		w.put(m.pages);
		w.put(static_cast<std::uint16_t>(m.servers.size()));
		for (const auto& e : m.servers) {
			detail::PutServer(w, e);
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> EncodeRvResolve(std::string_view a_code)
	{
		auto w = detail::Raw(MsgType::kRvResolve);
		w.str(a_code);
		return w.data();
	}

	struct RvIntroduce
	{
		std::string   address;
		std::uint16_t port{ 0 };
	};

	inline std::vector<std::uint8_t> Encode(const RvIntroduce& m)
	{
		auto w = detail::Raw(MsgType::kRvIntroduce);
		w.str(m.address);
		w.put(m.port);
		return w.data();
	}

	inline std::vector<std::uint8_t> EncodeRvPunch() { return detail::Raw(MsgType::kRvPunch).data(); }

	// Relay endpoints are ports on the rendezvous's own host (an empty address means "the rendezvous's
	// address", which both sides already know), so operators don't configure a public IP for it.
	struct RvRelayed
	{
		bool          ok{ false };
		std::string   address;  // empty: the rendezvous's host
		std::uint16_t port{ 0 };
		std::string   reason;   // when !ok: why (no such code, relay full, ...)
	};

	struct RvRelayOpen
	{
		std::string   address;  // empty: the rendezvous's host
		std::uint16_t port{ 0 };
	};

	inline std::vector<std::uint8_t> EncodeRvRelayRequest(std::string_view a_code)
	{
		auto w = detail::Raw(MsgType::kRvRelayRequest);
		w.str(a_code);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const RvRelayed& m)
	{
		auto w = detail::Raw(MsgType::kRvRelayed);
		w.put(static_cast<std::uint8_t>(m.ok));
		w.str(m.address);
		w.put(m.port);
		w.str(m.reason);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const RvRelayOpen& m)
	{
		auto w = detail::Raw(MsgType::kRvRelayOpen);
		w.str(m.address);
		w.put(m.port);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const RvResolved& m)
	{
		auto w = detail::Raw(MsgType::kRvResolved);
		w.put(static_cast<std::uint8_t>(m.found));
		if (m.found) {
			detail::PutServer(w, m.server);
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> EncodeBye()
	{
		Writer w;
		w.put(MsgType::kBye);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const HostInfo& m)
	{
		Writer w;
		w.put(MsgType::kHost);
		w.put(m.hostId);
		return w.data();
	}

	inline std::int16_t PackYaw(float a_yaw)
	{
		return static_cast<std::int16_t>(std::lround(std::remainder(a_yaw, 6.2831853f) / 3.14159265f * 32767.0f));
	}

	inline float UnpackYaw(std::int16_t a_q) { return a_q / 32767.0f * 3.14159265f; }

	inline std::vector<std::uint8_t> Encode(const NpcBatch& m)
	{
		Writer w;
		w.put(MsgType::kNpcBatch);
		w.put(m.tick);
		w.put(m.space);
		w.put(static_cast<std::uint16_t>(m.npcs.size()));
		for (const auto& n : m.npcs) {
			w.put(n.formId);
			w.put(n.pos);
			w.put(PackYaw(n.yaw));
			w.put(n.flags);
			w.put(n.furniture);
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const Spawn& m)
	{
		Writer w;
		w.put(MsgType::kSpawn);
		w.put(m.netId);
		w.put(m.base);
		w.put(m.space);
		w.put(m.pos);
		w.put(PackYaw(m.yaw));
		w.put(static_cast<std::uint8_t>((std::min)(m.items.size(), std::size_t{ 32 })));
		for (std::size_t i = 0; i < m.items.size() && i < 32; ++i) {
			w.put(m.items[i]);
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const Despawn& m)
	{
		Writer w;
		w.put(MsgType::kDespawn);
		w.put(m.netId);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const QuestStage& m)
	{
		Writer w;
		w.put(MsgType::kQuestStage);
		w.put(m.quest);
		w.put(m.stage);
		w.put(m.seq);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const NpcOwned& m)
	{
		Writer w;
		w.put(MsgType::kNpcOwned);
		w.put(static_cast<std::uint16_t>(m.formIds.size()));
		for (auto id : m.formIds) {
			w.put(id);
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const Welcome& m)
	{
		Writer w;
		w.put(MsgType::kWelcome);
		w.put(m.yourId);
		w.put(static_cast<std::uint16_t>(m.peers.size()));
		for (const auto& p : m.peers) {
			w.put(p.id);
			w.str(p.name);
			w.put(p.runtime);
		}
		w.put(m.session);
		w.put(static_cast<std::uint8_t>((m.resumed ? 1 : 0) | (m.serverRunsQuests ? 2 : 0)));
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(MsgType a_type, const PeerInfo& p)
	{
		Writer w;
		w.put(a_type);
		w.put(p.id);
		w.str(p.name);
		w.put(p.runtime);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const Reject& m)
	{
		Writer w;
		w.put(MsgType::kReject);
		w.str(m.reason);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const Pose& m)
	{
		Writer w;
		w.put(MsgType::kPose);
		w.put(m.playerId);
		w.put(m.tick);
		w.put(m.space);
		w.put(m.rootPos);
		w.put(m.rootYaw);
		detail::PutRel(w, m.hmd);
		detail::PutRel(w, m.left);
		detail::PutRel(w, m.right);
		w.put(m.fingers);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const ModEvent& m)
	{
		Writer w;
		w.put(MsgType::kModEvent);
		w.put(m.sender);
		w.put(m.target);
		w.str(m.ns);
		w.str(m.name);
		w.str(m.payload);
		if (m.tick != 0) {
			w.put(m.tick);
			w.put(m.seq);
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const TimeSync& m)
	{
		Writer w;
		w.put(MsgType::kTimeSync);
		w.put(m.clientSent);
		w.put(m.serverTime);
		if (m.hasTick) {
			w.put(m.serverTick);
		}
		return w.data();
	}

	inline std::optional<TimeSync> DecodeTimeSync(const std::uint8_t* d, std::size_t n)
	{
		if (n < 2) {
			return std::nullopt;
		}
		Reader   r(d + 2, n - 2);
		TimeSync m;
		if (r.get(m.clientSent) && r.get(m.serverTime)) {
			m.hasTick = r.get(m.serverTick);  // (round 447: a new server's answer; an old one's ends here)
			return m;
		}
		return std::nullopt;
	}

	inline std::vector<std::uint8_t> Encode(const EngineCmd& m)
	{
		Writer w;
		w.put(MsgType::kEngineCmd);
		w.put(m.seq);
		w.put(m.quest);
		w.str(m.native);
		w.put(m.target);
		w.put(m.alias);
		const auto n = static_cast<std::uint8_t>(std::min<std::size_t>(m.args.size(), 32));
		w.put(n);
		for (std::size_t k = 0; k < n; ++k) {
			const auto& a = m.args[k];
			w.put(a.kind);
			switch (a.kind) {
			case CmdArg::Kind::kInt: w.put(a.i); break;
			case CmdArg::Kind::kFloat: w.put(a.f); break;
			case CmdArg::Kind::kBool: w.put(static_cast<std::uint8_t>(a.i != 0)); break;
			case CmdArg::Kind::kString: w.str(a.str); break;
			case CmdArg::Kind::kForm: w.put(a.form); w.str(a.str); break;
			default: break;
			}
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const VoteOpen& m)
	{
		Writer w;
		w.put(MsgType::kVoteOpen);
		w.put(m.id);
		w.str(m.question);
		const auto n = static_cast<std::uint8_t>(std::min<std::size_t>(m.options.size(), 16));
		w.put(n);
		for (std::size_t k = 0; k < n; ++k) {
			w.str(m.options[k]);
		}
		w.put(static_cast<std::uint8_t>(std::min<std::size_t>(m.candidates.size(), 16)));
		for (std::size_t k = 0; k < m.candidates.size() && k < 16; ++k) {
			w.put(m.candidates[k]);
		}
		w.put(m.seconds);
		w.put(static_cast<std::uint8_t>((m.tiebreak ? 1 : 0) | (m.longVote ? 2 : 0)));
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const VoteBallot& m)
	{
		Writer w;
		w.put(MsgType::kVoteBallot);
		w.put(m.id);
		w.put(static_cast<std::uint8_t>(std::min<std::size_t>(m.ranking.size(), 16)));
		for (std::size_t k = 0; k < m.ranking.size() && k < 16; ++k) {
			w.put(m.ranking[k]);
		}
		w.put(static_cast<std::uint8_t>(m.locked));
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const VoteStatus& m)
	{
		Writer w;
		w.put(MsgType::kVoteStatus);
		w.put(m.id);
		w.put(m.seconds);
		w.put(static_cast<std::uint16_t>(std::min<std::size_t>(m.locked.size(), 256)));
		for (std::size_t k = 0; k < m.locked.size() && k < 256; ++k) {
			w.put(m.locked[k]);
		}
		w.put(m.voters);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const VoteResult& m)
	{
		Writer w;
		w.put(MsgType::kVoteResult);
		w.put(m.id);
		w.put(m.option);
		w.put(static_cast<std::uint8_t>(m.byDice));
		w.str(m.summary);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const LoadOrder& m)
	{
		Writer w;
		w.put(MsgType::kLoadOrder);
		w.put(static_cast<std::uint16_t>(std::min<std::size_t>(m.plugins.size(), 254)));
		for (std::size_t k = 0; k < m.plugins.size() && k < 254; ++k) {
			w.str(m.plugins[k]);
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const Appearance& m)
	{
		Writer w;
		w.put(MsgType::kAppearance);
		w.put(m.player);
		w.put(m.race);
		w.put(static_cast<std::uint8_t>(m.female));
		w.put(m.weight);
		w.put(m.height);
		w.put(m.hairColor);
		w.put(m.faceDetails);
		w.put(m.skinColor);
		w.put(static_cast<std::uint8_t>(std::min<std::size_t>(m.headParts.size(), 32)));
		for (std::size_t k = 0; k < m.headParts.size() && k < 32; ++k) w.put(m.headParts[k]);
		w.put(static_cast<std::uint8_t>(std::min<std::size_t>(m.morphs.size(), 64)));
		for (std::size_t k = 0; k < m.morphs.size() && k < 64; ++k) w.put(m.morphs[k]);
		w.put(static_cast<std::uint8_t>(std::min<std::size_t>(m.presets.size(), 16)));
		for (std::size_t k = 0; k < m.presets.size() && k < 16; ++k) w.put(m.presets[k]);
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const Decisions& m)
	{
		Writer w;
		w.put(MsgType::kDecisions);
		w.put(static_cast<std::uint16_t>(std::min<std::size_t>(m.fragments.size(), 1024)));
		for (std::size_t k = 0; k < m.fragments.size() && k < 1024; ++k) {
			w.put(m.fragments[k].quest);
			w.put(m.fragments[k].stage);
			w.str(m.fragments[k].function);
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const WorldWatch& m)
	{
		Writer w;
		w.put(MsgType::kWorldWatch);
		const auto n = std::min<std::size_t>(m.refs.size(), 4096);
		w.put(static_cast<std::uint16_t>(n));
		for (std::size_t k = 0; k < n; ++k) {
			w.put(m.refs[k]);
		}
		return w.data();
	}

	inline std::vector<std::uint8_t> Encode(const WorldState& m)
	{
		Writer w;
		w.put(MsgType::kWorldState);
		w.put(m.seq);
		w.put(m.space);
		w.put(m.controls);
		w.put(static_cast<std::uint8_t>(m.essential));
		w.put(m.health);
		const auto nr = std::min<std::size_t>(m.refs.size(), 1024);
		w.put(static_cast<std::uint16_t>(nr));
		for (std::size_t k = 0; k < nr; ++k) {
			const auto& r = m.refs[k];
			w.put(r.form);
			w.put(r.flags);
			w.put(r.open);
			w.put(r.pose);
			w.put(r.furniture);
			for (const auto c : r.pos) {
				w.put(c);
			}
			w.str(r.name.substr(0, 63));
		}
		const auto nq = std::min<std::size_t>(m.quests.size(), 1024);
		w.put(static_cast<std::uint16_t>(nq));
		for (std::size_t k = 0; k < nq; ++k) {
			w.put(m.quests[k].first);
			w.put(m.quests[k].second);
		}
		return w.data();
	}

	inline std::optional<MsgType> PeekType(const std::uint8_t* a_data, std::size_t a_size)
	{
		if (a_size < sizeof(MsgType)) {
			return std::nullopt;
		}
		MsgType t{};
		std::memcpy(&t, a_data, sizeof t);
		return t;
	}

	// Decoders skip the type header and return nullopt on truncated/garbled input.
	inline std::optional<Hello> DecodeHello(const std::uint8_t* d, std::size_t n)
	{
		Reader r(d + 2, n - 2);
		Hello  m;
		std::uint8_t req{ 1 };
		if (r.get(m.protocol) && r.str(m.build) && r.str(m.name) && r.get(m.runtime)) {
			if (r.get(req)) {  // absent in older hellos; the version check rejects those anyway
				m.requestHost = req != 0;
			}
			std::uint8_t obs{ 0 };
			if (r.get(obs)) {
				m.observer = obs != 0;
			}
			if (r.get(m.resume)) {
				r.str(m.password);
			}
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<ServerInfo> DecodeServerInfo(const std::uint8_t* d, std::size_t n)
	{
		Reader     r(d + 2, n - 2);
		ServerInfo m;
		if (detail::GetInfo(r, m)) {
			return m;
		}
		return std::nullopt;
	}

	// Rendezvous decoders take the whole datagram (magic included) and check its type themselves.
	namespace detail
	{
		inline std::optional<Reader> RawBody(const std::uint8_t* d, std::size_t n, MsgType a_t)
		{
			if (PeekRaw(d, n) != a_t) {
				return std::nullopt;
			}
			constexpr std::size_t head = sizeof kRawMagic + sizeof(MsgType);
			return Reader(d + head, n - head);
		}
	}

	inline std::optional<RvRegister> DecodeRvRegister(const std::uint8_t* d, std::size_t n)
	{
		auto         r = detail::RawBody(d, n, MsgType::kRvRegister);
		RvRegister   m;
		std::uint8_t listed{ 0 };
		if (r && detail::GetInfo(*r, m.info) && r->get(listed) && r->str(m.code) && r->get(m.token)) {
			m.listed = listed != 0;
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<RvRegistered> DecodeRvRegistered(const std::uint8_t* d, std::size_t n)
	{
		auto         r = detail::RawBody(d, n, MsgType::kRvRegistered);
		RvRegistered m;
		if (r && r->str(m.code) && r->get(m.token) && r->str(m.publicAddress) && r->get(m.publicPort)) {
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<std::uint16_t> DecodeRvListRequest(const std::uint8_t* d, std::size_t n)
	{
		auto          r = detail::RawBody(d, n, MsgType::kRvListRequest);
		std::uint16_t page{ 0 };
		if (r && r->get(page)) {
			return page;
		}
		return std::nullopt;
	}

	inline std::optional<RvList> DecodeRvList(const std::uint8_t* d, std::size_t n)
	{
		auto          r = detail::RawBody(d, n, MsgType::kRvList);
		RvList        m;
		std::uint16_t count{ 0 };
		if (!(r && r->get(m.page) && r->get(m.pages) && r->get(count))) {
			return std::nullopt;
		}
		for (std::uint16_t i = 0; i < count; ++i) {
			RvServer e;
			if (!detail::GetServer(*r, e)) {
				return std::nullopt;
			}
			m.servers.push_back(std::move(e));
		}
		return m;
	}

	inline std::optional<std::string> DecodeRvResolve(const std::uint8_t* d, std::size_t n)
	{
		auto        r = detail::RawBody(d, n, MsgType::kRvResolve);
		std::string code;
		if (r && r->str(code)) {
			return code;
		}
		return std::nullopt;
	}

	inline std::optional<std::string> DecodeRvRelayRequest(const std::uint8_t* d, std::size_t n)
	{
		auto        r = detail::RawBody(d, n, MsgType::kRvRelayRequest);
		std::string code;
		if (r && r->str(code)) {
			return code;
		}
		return std::nullopt;
	}

	inline std::optional<RvRelayed> DecodeRvRelayed(const std::uint8_t* d, std::size_t n)
	{
		auto         r = detail::RawBody(d, n, MsgType::kRvRelayed);
		RvRelayed    m;
		std::uint8_t ok{ 0 };
		if (r && r->get(ok) && r->str(m.address) && r->get(m.port) && r->str(m.reason)) {
			m.ok = ok != 0;
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<RvRelayOpen> DecodeRvRelayOpen(const std::uint8_t* d, std::size_t n)
	{
		auto        r = detail::RawBody(d, n, MsgType::kRvRelayOpen);
		RvRelayOpen m;
		if (r && r->str(m.address) && r->get(m.port)) {
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<RvIntroduce> DecodeRvIntroduce(const std::uint8_t* d, std::size_t n)
	{
		auto        r = detail::RawBody(d, n, MsgType::kRvIntroduce);
		RvIntroduce m;
		if (r && r->str(m.address) && r->get(m.port)) {
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<RvResolved> DecodeRvResolved(const std::uint8_t* d, std::size_t n)
	{
		auto         r = detail::RawBody(d, n, MsgType::kRvResolved);
		RvResolved   m;
		std::uint8_t found{ 0 };
		if (!(r && r->get(found))) {
			return std::nullopt;
		}
		m.found = found != 0;
		if (m.found && !detail::GetServer(*r, m.server)) {
			return std::nullopt;
		}
		return m;
	}

	inline std::optional<Welcome> DecodeWelcome(const std::uint8_t* d, std::size_t n)
	{
		Reader        r(d + 2, n - 2);
		Welcome       m;
		std::uint16_t count{};
		if (!(r.get(m.yourId) && r.get(count))) {
			return std::nullopt;
		}
		for (std::uint16_t i = 0; i < count; ++i) {
			PeerInfo p;
			if (!(r.get(p.id) && r.str(p.name) && r.get(p.runtime))) {
				return std::nullopt;
			}
			m.peers.push_back(std::move(p));
		}
		std::uint8_t resumed{ 0 };
		if (r.get(m.session) && r.get(resumed)) {
			m.resumed = (resumed & 1) != 0;
			m.serverRunsQuests = (resumed & 2) != 0;
		}
		return m;
	}

	inline std::optional<PeerInfo> DecodePeer(const std::uint8_t* d, std::size_t n)
	{
		Reader   r(d + 2, n - 2);
		PeerInfo p;
		if (r.get(p.id) && r.str(p.name) && r.get(p.runtime)) {
			return p;
		}
		return std::nullopt;
	}

	inline std::optional<Reject> DecodeReject(const std::uint8_t* d, std::size_t n)
	{
		Reader r(d + 2, n - 2);
		Reject m;
		if (r.str(m.reason)) {
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<Pose> DecodePose(const std::uint8_t* d, std::size_t n)
	{
		Reader r(d + 2, n - 2);
		Pose   m;
		if (r.get(m.playerId) && r.get(m.tick) && r.get(m.space) && r.get(m.rootPos) && r.get(m.rootYaw) &&
			detail::GetRel(r, m.hmd) && detail::GetRel(r, m.left) && detail::GetRel(r, m.right) && r.get(m.fingers)) {
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<HostInfo> DecodeHost(const std::uint8_t* d, std::size_t n)
	{
		Reader   r(d + 2, n - 2);
		HostInfo m;
		if (r.get(m.hostId)) {
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<NpcBatch> DecodeNpcBatch(const std::uint8_t* d, std::size_t n)
	{
		Reader        r(d + 2, n - 2);
		NpcBatch      m;
		std::uint16_t count{};
		if (!(r.get(m.tick) && r.get(m.space) && r.get(count))) {
			return std::nullopt;
		}
		m.npcs.reserve(count);
		for (std::uint16_t i = 0; i < count; ++i) {
			NpcState     s;
			std::int16_t yaw{};
			if (!(r.get(s.formId) && r.get(s.pos) && r.get(yaw) && r.get(s.flags) && r.get(s.furniture))) {
				return std::nullopt;
			}
			s.yaw = UnpackYaw(yaw);
			m.npcs.push_back(s);
		}
		return m;
	}

	inline std::optional<Spawn> DecodeSpawn(const std::uint8_t* d, std::size_t n)
	{
		Reader       r(d + 2, n - 2);
		Spawn        m;
		std::int16_t yaw{};
		std::uint8_t count{};
		if (!(r.get(m.netId) && r.get(m.base) && r.get(m.space) && r.get(m.pos) && r.get(yaw) && r.get(count))) {
			return std::nullopt;
		}
		m.yaw = UnpackYaw(yaw);
		for (std::uint8_t i = 0; i < count; ++i) {
			std::uint32_t id{};
			if (!r.get(id)) {
				return std::nullopt;
			}
			m.items.push_back(id);
		}
		return m;
	}

	inline std::optional<Despawn> DecodeDespawn(const std::uint8_t* d, std::size_t n)
	{
		Reader  r(d + 2, n - 2);
		Despawn m;
		if (r.get(m.netId)) {
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<QuestStage> DecodeQuestStage(const std::uint8_t* d, std::size_t n)
	{
		Reader     r(d + 2, n - 2);
		QuestStage m;
		if (r.get(m.quest) && r.get(m.stage) && r.get(m.seq)) {
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<NpcOwned> DecodeNpcOwned(const std::uint8_t* d, std::size_t n)
	{
		Reader        r(d + 2, n - 2);
		NpcOwned      m;
		std::uint16_t count{};
		if (!r.get(count)) {
			return std::nullopt;
		}
		for (std::uint16_t i = 0; i < count; ++i) {
			std::uint32_t id{};
			if (!r.get(id)) {
				return std::nullopt;
			}
			m.formIds.push_back(id);
		}
		return m;
	}

	inline std::optional<EngineCmd> DecodeEngineCmd(const std::uint8_t* d, std::size_t n)
	{
		Reader       r(d + 2, n - 2);
		EngineCmd    m;
		std::uint8_t count{};
		if (!(r.get(m.seq) && r.get(m.quest) && r.str(m.native) && r.get(m.target) && r.get(m.alias) && r.get(count)) || count > 32) {
			return std::nullopt;
		}
		for (std::uint8_t k = 0; k < count; ++k) {
			CmdArg a;
			bool   ok = r.get(a.kind);
			std::uint8_t b{};
			switch (a.kind) {
			case CmdArg::Kind::kNone: break;
			case CmdArg::Kind::kInt: ok = ok && r.get(a.i); break;
			case CmdArg::Kind::kFloat: ok = ok && r.get(a.f); break;
			case CmdArg::Kind::kBool: ok = ok && r.get(b); a.i = b != 0; break;
			case CmdArg::Kind::kString: ok = ok && r.str(a.str); break;
			case CmdArg::Kind::kForm: ok = ok && r.get(a.form) && r.str(a.str); break;
			default: ok = false;
			}
			if (!ok) {
				return std::nullopt;
			}
			m.args.push_back(std::move(a));
		}
		return m;
	}

	inline std::optional<VoteOpen> DecodeVoteOpen(const std::uint8_t* d, std::size_t n)
	{
		Reader       r(d + 2, n - 2);
		VoteOpen     m;
		std::uint8_t count{}, flags{};
		if (!(r.get(m.id) && r.str(m.question) && r.get(count)) || count > 16) {
			return std::nullopt;
		}
		m.options.resize(count);
		for (auto& o : m.options) {
			if (!r.str(o)) {
				return std::nullopt;
			}
		}
		if (!r.get(count) || count > 16) {
			return std::nullopt;
		}
		m.candidates.resize(count);
		for (auto& c : m.candidates) {
			if (!r.get(c)) {
				return std::nullopt;
			}
		}
		if (!(r.get(m.seconds) && r.get(flags))) {
			return std::nullopt;
		}
		m.tiebreak = flags & 1, m.longVote = (flags & 2) != 0;
		return m;
	}

	inline std::optional<VoteBallot> DecodeVoteBallot(const std::uint8_t* d, std::size_t n)
	{
		Reader       r(d + 2, n - 2);
		VoteBallot   m;
		std::uint8_t count{}, locked{};
		if (!(r.get(m.id) && r.get(count)) || count > 16) {
			return std::nullopt;
		}
		m.ranking.resize(count);
		for (auto& o : m.ranking) {
			if (!r.get(o)) {
				return std::nullopt;
			}
		}
		if (!r.get(locked)) {
			return std::nullopt;
		}
		m.locked = locked != 0;
		return m;
	}

	inline std::optional<VoteStatus> DecodeVoteStatus(const std::uint8_t* d, std::size_t n)
	{
		Reader        r(d + 2, n - 2);
		VoteStatus    m;
		std::uint16_t count{};
		if (!(r.get(m.id) && r.get(m.seconds) && r.get(count))) {
			return std::nullopt;
		}
		m.locked.resize(count);
		for (auto& p : m.locked) {
			if (!r.get(p)) {
				return std::nullopt;
			}
		}
		if (!r.get(m.voters)) {
			return std::nullopt;
		}
		return m;
	}

	inline std::optional<VoteResult> DecodeVoteResult(const std::uint8_t* d, std::size_t n)
	{
		Reader       r(d + 2, n - 2);
		VoteResult   m;
		std::uint8_t dice{};
		if (r.get(m.id) && r.get(m.option) && r.get(dice) && r.str(m.summary)) {
			m.byDice = dice != 0;
			return m;
		}
		return std::nullopt;
	}

	inline std::optional<LoadOrder> DecodeLoadOrder(const std::uint8_t* d, std::size_t n)
	{
		Reader        r(d + 2, n - 2);
		LoadOrder     m;
		std::uint16_t count{};
		if (!r.get(count) || count > 254) {
			return std::nullopt;
		}
		m.plugins.resize(count);
		for (auto& p : m.plugins) {
			if (!r.str(p)) {
				return std::nullopt;
			}
		}
		return m;
	}

	inline std::optional<Appearance> DecodeAppearance(const std::uint8_t* d, std::size_t n)
	{
		Reader       r(d + 2, n - 2);
		Appearance   m;
		std::uint8_t female{}, count{};
		if (!(r.get(m.player) && r.get(m.race) && r.get(female) && r.get(m.weight) && r.get(m.height) && r.get(m.hairColor) && r.get(m.faceDetails) &&
				r.get(m.skinColor) && r.get(count)) || count > 32) {
			return std::nullopt;
		}
		m.female = female != 0;
		m.headParts.resize(count);
		for (auto& p : m.headParts) if (!r.get(p)) return std::nullopt;
		if (!r.get(count) || count > 64) return std::nullopt;
		m.morphs.resize(count);
		for (auto& f : m.morphs) if (!r.get(f)) return std::nullopt;
		if (!r.get(count) || count > 16) return std::nullopt;
		m.presets.resize(count);
		for (auto& p : m.presets) if (!r.get(p)) return std::nullopt;
		return m;
	}

	inline std::optional<Decisions> DecodeDecisions(const std::uint8_t* d, std::size_t n)
	{
		Reader        r(d + 2, n - 2);
		Decisions     m;
		std::uint16_t count{};
		if (!r.get(count) || count > 1024) {
			return std::nullopt;
		}
		m.fragments.resize(count);
		for (auto& f : m.fragments) {
			if (!(r.get(f.quest) && r.get(f.stage) && r.str(f.function))) {
				return std::nullopt;
			}
		}
		return m;
	}

	inline std::optional<WorldWatch> DecodeWorldWatch(const std::uint8_t* d, std::size_t n)
	{
		Reader        r(d + 2, n - 2);
		WorldWatch    m;
		std::uint16_t count{};
		if (!r.get(count) || count > 4096) {
			return std::nullopt;
		}
		m.refs.resize(count);
		for (auto& f : m.refs) {
			if (!r.get(f)) {
				return std::nullopt;
			}
		}
		return m;
	}

	inline std::optional<WorldState> DecodeWorldState(const std::uint8_t* d, std::size_t n)
	{
		Reader        r(d + 2, n - 2);
		WorldState    m;
		std::uint8_t  essential{};
		std::uint16_t count{};
		if (!(r.get(m.seq) && r.get(m.space) && r.get(m.controls) && r.get(essential) && r.get(m.health) && r.get(count)) || count > 1024) {
			return std::nullopt;
		}
		m.essential = essential != 0;
		m.refs.resize(count);
		for (auto& x : m.refs) {
			if (!(r.get(x.form) && r.get(x.flags) && r.get(x.open) && r.get(x.pose) && r.get(x.furniture) && r.get(x.pos[0]) && r.get(x.pos[1]) && r.get(x.pos[2]) && r.str(x.name))) {
				return std::nullopt;
			}
		}
		if (!r.get(count) || count > 1024) {
			return std::nullopt;
		}
		m.quests.resize(count);
		for (auto& q : m.quests) {
			if (!(r.get(q.first) && r.get(q.second))) {
				return std::nullopt;
			}
		}
		return m;
	}

	inline std::optional<ModEvent> DecodeModEvent(const std::uint8_t* d, std::size_t n)
	{
		Reader   r(d + 2, n - 2);
		ModEvent m;
		if (r.get(m.sender) && r.get(m.target) && r.str(m.ns) && r.str(m.name) && r.str(m.payload)) {
			std::uint32_t tick{}, seq{};
			if (r.get(tick) && r.get(seq)) {  // (stamped)
				m.tick = tick;
				m.seq = seq;
			}
			return m;
		}
		return std::nullopt;
	}
}
