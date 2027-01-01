#include "Grants.h"

#include "Gates.h"
#include "GrantRules.h"
#include "Loot.h"
#include "Net.h"
#include "Quests.h"
#include "ScriptArgs.h"
#include "Tune.h"
#include "WireWords.h"
#include "Unresolved.h"

#include <algorithm>
#include <chrono>
#include <deque>
#include <fstream>
#include <map>
#include <mutex>
#include <optional>
#include <random>
#include <set>
#include <sstream>

#undef GetObject  // windows.h maps it to GetObjectA

namespace shieldkin::grants
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		constexpr const char* kNs = "shieldkin.grants";
		constexpr RE::FormID  kGold = 0x0000000F;
		constexpr auto        kFragmentWindow = std::chrono::seconds(8);
		constexpr auto        kStageWindow = std::chrono::seconds(4);
		constexpr auto        kHeartbeat = std::chrono::seconds(5);
		constexpr auto        kPoll = std::chrono::milliseconds(500);
		constexpr auto        kHudGap = std::chrono::milliseconds(1400);

		// A grant as the wire has it: the quest in the server's numbering, forms too.
		struct Rec
		{
			std::uint32_t quest{};
			std::uint16_t stage{};
			std::string   kind, scope, args;
		};

		struct Outgoing
		{
			std::uint64_t     gseq{};
			Rec               rec;
			Clock::time_point sentAt{};
		};

		struct Incoming
		{
			std::string   campaign;
			std::uint64_t n{};
			Rec           rec;
			bool          catchUp{ false };
		};

		enum class Phase { kOff, kHello, kReady, kLive };

		std::mutex                    g_lock;
		std::deque<sk::net::ModEvent> g_inbox;                                 // from the net thread
		std::map<std::string, std::map<std::uint64_t, Rec>> g_applied;        // campaign -> grant number -> grant: what this save holds
		std::atomic<bool>             g_reloaded{ true };                      // a save loaded (or a new game): start the conversation over
		bool                          g_loaded = false;
		std::string                   g_pid;
		Phase                         g_phase = Phase::kOff;
		std::uint16_t                 g_session = 0;
		std::string                   g_campaign;
		Clock::time_point             g_nextHello{}, g_nextBeat{}, g_nextPoll{}, g_nextHud{}, g_readySent{}, g_nextSend{}, g_reconcileAt{};
		bool                          g_catching = false;                      // ready sent, caught-up not yet heard
		bool                          g_recapDue = false;
		std::uint64_t                 g_catchCount = 0;
		std::vector<std::string>      g_recapQuests;
		std::deque<Incoming>          g_queue;                                 // to apply, in order
		std::set<std::uint64_t>       g_ackDue;
		// (r994, GrantLands) given, not yet seen there on a later frame: neither acknowledged nor, for a script's call, remembered. Main thread only.
		struct Pending
		{
			Incoming          in;
			int               before{};           // an item: how many the pack held before the give
			bool              remembered{};       // the engine added it at once, so a save made now holds it: the record is in g_applied already
			bool              again{};            // Reconcile's: remembered and acknowledged long ago, given again
			int               frames{};
			Clock::time_point at{};               // the last look
			double            age{};              // seconds of play since the give (a menu or a loading screen does not count)
		};
		std::vector<Pending>          g_pending;
		grantrules::Book              g_owed;                                  // grants that did not land: when the server's next replay is taken up
		std::set<std::uint64_t>       g_cannot;                                // grants naming forms this load order doesn't have (said once)
		std::vector<std::string>      g_catchLines, g_catchQuests;             // what the catch-up gave, and from which quests, for the recap
		std::deque<std::string>       g_hud;
		std::uint64_t                 g_gseq = 0;
		std::deque<Outgoing>          g_outbox;                                // captured here, not yet confirmed by the server
		Clock::time_point             g_suppressUntil{};                       // our own changes are not captured
		bool                          g_applyingNow = false;
		int                           g_captured = 0, g_confirmed = 0, g_appliedNow = 0, g_dropped = 0, g_reconciled = 0, g_fixed = 0;

		// attribution
		struct Fragment { RE::FormID quest{}; Clock::time_point at{}; };
		struct StageNote { RE::FormID quest{}; std::uint16_t stage{}; Clock::time_point at{}; };
		Fragment                          g_fragment;
		StageNote                         g_stageNote;
		std::map<RE::FormID, std::uint16_t> g_lastStage;

		double NowSecs() { return std::chrono::duration<double>(Clock::now().time_since_epoch()).count(); }

		std::string RandomId()
		{
			std::random_device rd;
			std::mt19937_64    g((static_cast<std::uint64_t>(rd()) << 32) ^ rd() ^ static_cast<std::uint64_t>(std::time(nullptr)));
			return std::format("{:016x}", g());
		}

		std::string Enc(const std::string& s)
		{
			std::string o;
			for (const unsigned char c : s) {
				if (std::isalnum(c) || c == '-' || c == '_' || c == '.') {
					o += static_cast<char>(c);
				} else {
					o += std::format("%{:02X}", c);
				}
			}
			return o.empty() ? "%" : o;
		}

		std::string Dec(const std::string& s)
		{
			if (s == "%") {
				return {};
			}
			std::string o;
			for (std::size_t i = 0; i < s.size(); ++i) {
				if (s[i] == '%' && i + 2 < s.size() && std::isxdigit(static_cast<unsigned char>(s[i + 1])) && std::isxdigit(static_cast<unsigned char>(s[i + 2]))) {
					o += static_cast<char>(std::strtol(s.substr(i + 1, 2).c_str(), nullptr, 16));
					i += 2;
				} else {
					o += s[i];
				}
			}
			return o;
		}

		std::string Ranges(const std::set<std::uint64_t>& a_set)
		{
			std::string out;
			for (auto it = a_set.begin(); it != a_set.end();) {
				auto a = *it, b = *it;
				for (++it; it != a_set.end() && *it == b + 1; ++it) {
					b = *it;
				}
				out += (out.empty() ? "" : ",") + (a == b ? std::to_string(a) : std::format("{}-{}", a, b));
			}
			return out.empty() ? "-" : out;
		}

		std::vector<std::string> Words(const std::string& a_s)
		{
			std::vector<std::string> out;
			std::istringstream       ss(a_s);
			for (std::string w; ss >> w;) {
				out.push_back(w);
			}
			return out;
		}

		RE::FormID Hex(const std::string& a_s) { return static_cast<RE::FormID>(std::strtoul(a_s.c_str(), nullptr, 16)); }

		void Send(const char* a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		RE::FormID Local(RE::FormID a_server)
		{
			return quests::ToLocal(a_server);
		}

		// --- the Papyrus we call (the same natives the story's scripts call) ------------------------------------------

		struct Arg
		{
			enum class K { kInt, kFloat, kBool, kString, kForm } k{ K::kInt };
			int         i{};
			float       f{};
			std::string s;
			RE::FormID  form{};
		};

		class Args : public RE::BSScript::IFunctionArguments
		{
		public:
			explicit Args(std::vector<Arg> a_args, std::string a_method = {}) :
				_args(std::move(a_args)), _method(std::move(a_method)) {}

			bool operator()(RE::BSScrapArray<RE::BSScript::Variable>& a_dst) const override
			{
				a_dst.resize(static_cast<std::uint32_t>(_args.size()));
				for (std::size_t k = 0; k < _args.size(); ++k) {
					const auto& a = _args[k];
					auto&       v = a_dst[static_cast<std::uint32_t>(k)];
					switch (a.k) {
					case Arg::K::kInt: v.SetSInt(a.i); break;
					case Arg::K::kFloat: v.SetFloat(a.f); break;
					case Arg::K::kBool: v.SetBool(a.i != 0); break;
					case Arg::K::kString: v.SetString(a.s); break;
					case Arg::K::kForm:
						script::PackForm(v, a.form, script::ParamType(_method, k), gates::Get().grantLands);  // (r994)
						break;
					}
				}
				return true;
			}

		private:
			std::vector<Arg> _args;
			std::string      _method;
		};

		class Done : public RE::BSScript::IStackCallbackFunctor
		{
		public:
			void operator()(RE::BSScript::Variable) override {}
			void SetObject(const RE::BSTSmartPointer<RE::BSScript::Object>&) override {}
		};

		Arg I(int v) { Arg a; a.k = Arg::K::kInt; a.i = v; return a; }
		Arg F(float v) { Arg a; a.k = Arg::K::kFloat; a.f = v; return a; }
		Arg B(bool v) { Arg a; a.k = Arg::K::kBool; a.i = v; return a; }
		Arg S(std::string v) { Arg a; a.k = Arg::K::kString; a.s = std::move(v); return a; }
		Arg Fm(RE::FormID v) { Arg a; a.k = Arg::K::kForm; a.form = v; return a; }

		bool CallOn(RE::TESForm* a_form, const char* a_method, std::vector<Arg> a_args)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			if (!vm || !a_form) {
				return false;
			}
			Args                                                   args(std::move(a_args), a_method);
			RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor> none = RE::make_smart<Done>();
			RE::BSScript::Variable                                 self;
			RE::BSScript::PackHandle(&self, a_form, static_cast<RE::VMTypeID>(a_form->GetFormType()));
			auto object = self.GetObject();
			return object && vm->DispatchMethodCall(object, a_method, &args, none);
		}

		bool CallStatic(const char* a_class, const char* a_method, std::vector<Arg> a_args)
		{
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			if (!vm) {
				return false;
			}
			Args                                                   args(std::move(a_args), a_method);
			RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor> none = RE::make_smart<Done>();
			return vm->DispatchStaticCall(a_class, a_method, &args, none);
		}

		// --- settings -------------------------------------------------------------------------------------------------

		bool Gate() { return gates::Get().storyGrants; }

		void Load()
		{
			g_loaded = true;
			std::string suffix;
			if (const char* n = std::getenv("SHIELDKIN_NAME"); n && *n) {
				suffix = std::string("-") + n;
			}
			const std::string idFile = "Data/SKSE/Plugins/ShieldKin-coop-id" + suffix + ".txt";  // (the same player id as the co-op rules')
			{
				std::ifstream f(idFile);
				std::getline(f, g_pid);
			}
			if (g_pid.size() < 8) {
				g_pid = RandomId();
				std::ofstream o(idFile);
				o << g_pid << '\n';
			}
			// Sequence numbers only increase, even across restarts (the server keys a grant by quest, stage and this).
			g_gseq = static_cast<std::uint64_t>(std::time(nullptr) - 1'700'000'000) * 16;
			logger::info("grants: on; pid {}; capture on the story authority, attribution window {} s after a fragment, {} s after a stage", g_pid,
				std::chrono::duration<double>(kFragmentWindow).count(), std::chrono::duration<double>(kStageWindow).count());
		}

		bool InWorld()
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* ui = RE::UI::GetSingleton();
			return player && player->Is3DLoaded() && ui && !ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) && !ui->IsMenuOpen(RE::MainMenu::MENU_NAME);
		}

		// This game is the story authority: the world host, running its own quests. (When the server runs them, its runtime
		// emits the grants; campaigns.md build order 6.)
		bool Authority()
		{
			// (r966) with NoHostWords no game ever is: a gift is the server's own scripts' (server SK_GRANTS_SERVER_ONLY refuses a capture)
			return !gates::Get().noHostWords && net::MyId() != 0 && net::IsWorldHost() && !quests::ServerRuns();
		}

		// --- naming ---------------------------------------------------------------------------------------------------

		std::string NameOf(RE::FormID a_local)
		{
			auto* f = RE::TESForm::LookupByID(a_local);
			if (!f) {
				return std::format("{:08X}", a_local);
			}
			const char* n = f->GetName();
			return n && *n ? n : std::format("{:08X}", a_local);
		}

		std::string QuestName(std::uint32_t a_serverQuest)
		{
			auto* q = RE::TESForm::LookupByID<RE::TESQuest>(Local(a_serverQuest));
			if (!q) {
				return std::format("{:08X}", a_serverQuest);
			}
			const char* n = q->GetName();
			if (n && *n) {
				return n;
			}
			const char* e = q->GetFormEditorID();
			return e && *e ? e : std::format("{:08X}", a_serverQuest);
		}

		// What a grant says to the player, e.g. "250 Gold", "Learned the word Wuld".
		std::string Describe(const Rec& r)
		{
			const auto t = Words(r.args);
			const auto name = [&](std::size_t k) { return t.size() > k ? NameOf(Local(Hex(t[k]))) : std::string("?"); };
			if (r.kind == "item" && t.size() == 2) {
				const int n = std::atoi(t[1].c_str());
				const auto item = Hex(t[0]) == kGold ? std::string("gold") : name(0);
				return n >= 0 ? std::format("{} {}", n, item) : std::format("Lost {} {}", -n, item);
			}
			if (r.kind == "word" && t.size() == 2) {
				return t[1] == "unlock" ? std::format("Unlocked the word {}", name(0)) : std::format("Learned the word {}", name(0));
			}
			if (r.kind == "shout") return std::format("Learned the shout {}", name(0));
			if (r.kind == "souls") return std::format("{} dragon soul{}", std::atoi(t.empty() ? "0" : t[0].c_str()), t.empty() || t[0] == "1" ? "" : "s");
			if (r.kind == "spell") return std::format("Learned {}", name(0));
			if (r.kind == "perk") return std::format("Gained the perk {}", name(0));
			if (r.kind == "faction" && t.size() == 2) return t[1] == "-1" ? std::format("Left {}", name(0)) : std::format("Joined {} (rank {})", name(0), t[1]);
			if (r.kind == "map") return std::format("{} added to your map", name(0));
			return r.kind + " " + r.args;
		}

		void Hud(const std::string& a_text) { RE::SendHUDMessage::ShowHUDMessage(a_text.c_str()); }

		// --- capture --------------------------------------------------------------------------------------------------

		bool StoryQuest(RE::TESQuest* a_q)
		{
			if (!a_q) {
				return false;
			}
			if (tune::Get("grants.anyQuest", 0.0f) != 0.0f) {
				return true;
			}
			const auto type = a_q->GetType();
			return type != RE::QUEST_DATA::Type::kNone && type != RE::QUEST_DATA::Type::kMiscellaneous;
		}

		struct Attr { RE::FormID quest{}; std::uint16_t stage{}; const char* how{ "" }; };

		// Which story quest an effect belongs to, if any. Call with g_lock held.
		std::optional<Attr> Attribute()
		{
			const auto now = Clock::now();
			const auto stageOf = [&](RE::FormID q) -> std::uint16_t {
				const auto it = g_lastStage.find(q);
				return it == g_lastStage.end() ? 0 : it->second;
			};
			if (g_fragment.quest && now - g_fragment.at <= kFragmentWindow && StoryQuest(RE::TESForm::LookupByID<RE::TESQuest>(g_fragment.quest))) {
				return Attr{ g_fragment.quest, stageOf(g_fragment.quest), "fragment" };
			}
			if (g_stageNote.quest && now - g_stageNote.at <= kStageWindow && StoryQuest(RE::TESForm::LookupByID<RE::TESQuest>(g_stageNote.quest))) {
				return Attr{ g_stageNote.quest, g_stageNote.stage, "stage" };
			}
			return std::nullopt;
		}

		bool Capturing()
		{
			return Gate() && g_phase == Phase::kLive && !g_applyingNow && Clock::now() >= g_suppressUntil && Authority();
		}

		// Records a grant (args: forms in this game's numbering; they go on the wire in the server's). Game thread.
		bool Capture(const char* a_kind, const std::string& a_localArgs)
		{
			std::scoped_lock l(g_lock);
			const auto       a = Attribute();
			if (!a) {
				return false;  // not the story's: the player's own loot, purchase, level-up
			}
			const auto  server = quests::ToServer(a->quest);
			std::string args;
			for (const auto& w : Words(a_localArgs)) {
				// forms are 8 hex digits and map; counts and words pass through
				if (w.size() == 8 && std::all_of(w.begin(), w.end(), [](unsigned char c) { return std::isxdigit(c); })) {
					const auto s = quests::ToServer(Hex(w));
					if (!s) {
						logger::info("grants: {} {} not captured: a form this load order can't name for the server", a_kind, a_localArgs);
						++g_dropped;
						return false;
					}
					args += std::format("{}{:08X}", args.empty() ? "" : " ", s);
				} else {
					args += (args.empty() ? "" : " ") + w;
				}
			}
			if (!server) {
				++g_dropped;
				return false;
			}
			const std::string kind = a_kind;
			const char*       scope = (kind == "faction" || kind == "map") ? "campaign" : "character";
			Outgoing          o;
			o.gseq = ++g_gseq;
			o.rec = Rec{ server, a->stage, kind, scope, args };
			g_outbox.push_back(std::move(o));
			++g_captured;
			logger::info("grants: captured {} {} for '{}' stage {} ({}): {}", kind, args, NameOf(a->quest), a->stage, a->how, Describe(g_outbox.back().rec));
			return true;
		}

		bool IsQuestItem(RE::PlayerCharacter* a_player, RE::TESBoundObject* a_base)
		{
			auto inv = a_player->GetInventory([a_base](RE::TESBoundObject& o) { return &o == a_base; });
			const auto it = inv.find(a_base);
			return it != inv.end() && it->second.second && it->second.second->IsQuestObject();
		}

		// What a removal can mean without being the story's: arrows loosed, potions drunk, ingredients used up.
		bool Consumable(RE::TESBoundObject* a_base)
		{
			switch (a_base->GetFormType()) {
			case RE::FormType::Ammo:
			case RE::FormType::AlchemyItem:
			case RE::FormType::Ingredient:
			case RE::FormType::Scroll:
			case RE::FormType::SoulGem:
				return true;
			default:
				return false;
			}
		}

		struct Sinks final : RE::BSTEventSink<RE::TESContainerChangedEvent>, RE::BSTEventSink<RE::TESQuestStageEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESQuestStageEvent* a_e, RE::BSTEventSource<RE::TESQuestStageEvent>*) override
			{
				if (a_e && Gate()) {
					std::scoped_lock l(g_lock);
					g_stageNote = { a_e->formID, a_e->stage, Clock::now() };
					g_lastStage[a_e->formID] = a_e->stage;
				}
				return RE::BSEventNotifyControl::kContinue;
			}

			RE::BSEventNotifyControl ProcessEvent(const RE::TESContainerChangedEvent* a_e, RE::BSTEventSource<RE::TESContainerChangedEvent>*) override
			{
				if (!a_e || !Capturing() || a_e->itemCount == 0) {
					return RE::BSEventNotifyControl::kContinue;
				}
				// A script's AddItem: into the player from nowhere, no reference. A script's RemoveItem: out to nowhere.
				// (A pickup has a reference, a drop makes one, loot and barter name the other container.)
				const bool gain = a_e->newContainer == 0x14 && a_e->oldContainer == 0;
				const bool loss = a_e->oldContainer == 0x14 && a_e->newContainer == 0;
				if ((!gain && !loss) || a_e->reference.native_handle() != 0) {
					if ((a_e->newContainer == 0x14 || a_e->oldContainer == 0x14) && Clock::now() - g_stageNote.at < kStageWindow) {  // (diagnosis: why a change in a story window was not taken for a script's)
						logger::info("grants: container change {:08X} x{} {:08X} -> {:08X} ref {:08X} ignored (not a script's add or remove)", a_e->baseObj, a_e->itemCount, a_e->oldContainer, a_e->newContainer, a_e->reference.native_handle());
					}
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* player = RE::PlayerCharacter::GetSingleton();
				auto* base = RE::TESForm::LookupByID<RE::TESBoundObject>(a_e->baseObj);
				if (!player || !base || base->GetFormType() == RE::FormType::KeyMaster) {
					return RE::BSEventNotifyControl::kContinue;  // (story keys are the campaign overlay's: slice 3)
				}
				if (loss && Consumable(base)) {
					return RE::BSEventNotifyControl::kContinue;
				}
				if (gain && IsQuestItem(player, base)) {
					logger::info("grants: {:08X} is a quest object: not a grant (one real copy, campaigns.md section 4)", a_e->baseObj);
					return RE::BSEventNotifyControl::kContinue;
				}
				if (Capture("item", std::format("{:08X} {}", a_e->baseObj, gain ? std::abs(a_e->itemCount) : -std::abs(a_e->itemCount))) && gain && a_e->baseObj == kGold) {
					loot::Quest(std::abs(a_e->itemCount), true);  // the story authority's own game: its player keeps the party share of the reward too
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		Sinks g_sinks;

		// --- the player's state, polled -------------------------------------------------------------------------------

		struct Snapshot
		{
			std::set<RE::FormID>                    spells, perks, shouts, markers;
			std::map<RE::FormID, std::uint32_t>     words;    // word -> formFlags (known is bit 6)
			std::map<RE::FormID, int>               factions;
			int                                     souls{};
		};
		Snapshot g_snap;
		bool     g_snapValid = false;

		constexpr std::uint32_t kWordKnown = 1u << 6;
		// Which form-flag bit UnlockWord sets on a word is to be confirmed in the game (every change is logged with its flags;
		// "!grants words" lists them). [Tune] grants.unlockBit (default 7) says which; below 0 turns the unlock capture off.
		std::uint32_t UnlockBits()
		{
			const int bit = static_cast<int>(tune::Get("grants.unlockBit", 7.0f));
			return bit >= 0 && bit < 32 ? 1u << bit : 0u;
		}

		Snapshot Take(RE::PlayerCharacter* p)
		{
			Snapshot s;
			if (auto* dh = RE::TESDataHandler::GetSingleton()) {
				for (auto* sh : dh->GetFormArray<RE::TESShout>()) {
					if (sh && p->HasShout(sh)) {
						s.shouts.insert(sh->GetFormID());
					}
				}
				for (auto* w : dh->GetFormArray<RE::TESWordOfPower>()) {
					if (w) {
						s.words[w->GetFormID()] = w->GetFormFlags();
					}
				}
				for (auto* pk : dh->GetFormArray<RE::BGSPerk>()) {
					if (pk && p->HasPerk(pk)) {
						s.perks.insert(pk->GetFormID());
					}
				}
			}
			for (auto* sp : p->GetActorRuntimeData().addedSpells) {
				if (sp) {
					s.spells.insert(sp->GetFormID());
				}
			}
			p->VisitFactions([&](RE::TESFaction* f, std::int8_t rank) {
				if (f) {
					s.factions[f->GetFormID()] = rank;
				}
				return false;
			});
			if (tune::Get("grants.pollMaps", 1.0f) != 0.0f) {
				const auto& markers = REL::Module::IsVR() ? p->GetVRPlayerRuntimeData()->currentMapMarkers : p->GetPlayerRuntimeData().currentMapMarkers;
				for (const auto& h : markers) {
					if (auto ref = h.get()) {
						s.markers.insert(ref->GetFormID());
					}
				}
			}
			s.souls = static_cast<int>(std::lround(p->AsActorValueOwner()->GetActorValue(RE::ActorValue::kDragonSouls)));
			return s;
		}

		void Diff(const Snapshot& a_old, const Snapshot& a_new)
		{
			for (auto f : a_new.shouts) {
				if (!a_old.shouts.contains(f)) Capture("shout", std::format("{:08X}", f));
			}
			for (auto f : a_new.spells) {
				if (!a_old.spells.contains(f)) Capture("spell", std::format("{:08X}", f));
			}
			for (auto f : a_new.perks) {
				if (!a_old.perks.contains(f)) Capture("perk", std::format("{:08X}", f));
			}
			for (auto f : a_new.markers) {
				if (!a_old.markers.contains(f)) Capture("map", std::format("{:08X}", f));
			}
			for (const auto& [f, flags] : a_new.words) {
				const auto it = a_old.words.find(f);
				const auto before = it == a_old.words.end() ? flags : it->second;
				if (before == flags) continue;
				logger::info("grants: word {:08X} '{}' flags {:08X} -> {:08X}", f, NameOf(f), before, flags);
				if (!(before & kWordKnown) && (flags & kWordKnown)) Capture("word", std::format("{:08X} teach", f));
				if ((flags ^ before) & UnlockBits()) Capture("word", std::format("{:08X} unlock", f));
			}
			for (const auto& [f, rank] : a_new.factions) {
				const auto it = a_old.factions.find(f);
				if (it == a_old.factions.end() || it->second != rank) Capture("faction", std::format("{:08X} {}", f, rank));
			}
			for (const auto& [f, rank] : a_old.factions) {
				if (!a_new.factions.contains(f)) Capture("faction", std::format("{:08X} -1", f));
			}
			if (a_new.souls != a_old.souls) {
				Capture("souls", std::to_string(a_new.souls - a_old.souls));
			}
		}

		void Poll(RE::PlayerCharacter* p)
		{
			auto now = Snapshot(Take(p));
			const bool quiet = !Capturing();
			if (g_snapValid && !quiet) {
				Diff(g_snap, now);
			}
			g_snap = std::move(now);  // (our own changes, and a baseline after a load, are absorbed without capture)
			g_snapValid = true;
		}

		// --- apply ----------------------------------------------------------------------------------------------------

		// Gives the player what the grant says. False if this game can't (a form it doesn't have): nothing was done.
		bool Apply(const Rec& r)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (!p) {
				return false;
			}
			const auto t = Words(r.args);
			if (t.empty()) {
				return false;
			}
			const auto local = [&](std::size_t k) -> RE::FormID { return t.size() > k ? Local(Hex(t[k])) : 0; };
			g_applyingNow = true;
			g_suppressUntil = Clock::now() + std::chrono::seconds(4);
			bool ok = false;
			if (r.kind == "item" && t.size() == 2 && local(0)) {
				const int n = std::atoi(t[1].c_str());
				if (n > 0) {
					ok = CallOn(p, "AddItem", { Fm(local(0)), I(n), B(false) });
				} else if (auto* base = RE::TESForm::LookupByID<RE::TESBoundObject>(local(0))) {
					auto       inv = p->GetInventory([base](RE::TESBoundObject& o) { return &o == base; });
					const auto it = inv.find(base);
					const int  held = it != inv.end() ? it->second.first : 0;
					if (held > 0) {
						p->RemoveItem(base, (std::min)(held, -n), RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
					}
					ok = true;
				}
			} else if (r.kind == "word" && t.size() == 2 && local(0)) {
				ok = CallStatic("Game", t[1] == "unlock" ? "UnlockWord" : "TeachWord", { Fm(local(0)) });
			} else if (r.kind == "shout" && local(0)) {
				ok = CallOn(p, "AddShout", { Fm(local(0)) });
			} else if (r.kind == "souls" && t.size() == 1) {
				ok = CallOn(p, "ModActorValue", { S("DragonSouls"), F(static_cast<float>(std::atoi(t[0].c_str()))) });
			} else if (r.kind == "spell" && local(0)) {
				ok = CallOn(p, "AddSpell", { Fm(local(0)), B(false) });
			} else if (r.kind == "perk" && local(0)) {
				ok = CallOn(p, "AddPerk", { Fm(local(0)) });
			} else if (r.kind == "faction" && t.size() == 2 && local(0)) {
				const int rank = std::atoi(t[1].c_str());
				ok = rank < 0 ? CallOn(p, "RemoveFromFaction", { Fm(local(0)) }) : (CallOn(p, "AddToFaction", { Fm(local(0)) }) && CallOn(p, "SetFactionRank", { Fm(local(0)), I(rank) }));
			} else if (r.kind == "map" && local(0)) {
				ok = CallOn(RE::TESForm::LookupByID(local(0)), "AddToMap", { B(false) });  // (r966: as the story's call: shown, not travelled to. A place the party may travel to is travel.rs's fact)
			}
			g_applyingNow = false;
			return ok;
		}

		// (r994, GrantLands) The same give, by calls that work. `sync`: done by the engine before it returned, and there already.
		// The kinds that must happen exactly once (items, gold, souls) are the engine's own calls, so the give and its record are one step
		// for a save; the rest can be given twice without harm and stay the story's script functions, seen to have worked afterwards.
		struct Gave
		{
			bool called{};  // false: this game can't (a form it doesn't have)
			bool sync{};
			int  before{};
		};
		Gave Give(const Rec& r)
		{
			auto*      p = RE::PlayerCharacter::GetSingleton();
			const auto t = Words(r.args);
			if (!p || t.empty() || (r.kind != "souls" && !RE::TESForm::LookupByID(Local(Hex(t[0]))))) {
				return {};
			}
			Gave out;
			if (r.kind == "item" && t.size() == 2 && std::atoi(t[1].c_str()) > 0) {
				g_applyingNow = true;
				g_suppressUntil = Clock::now() + std::chrono::seconds(4);
				if (const auto a = script::AddNow(Local(Hex(t[0])), std::atoi(t[1].c_str()))) {
					out = { true, a->after >= a->before + std::atoi(t[1].c_str()), a->before };
				}
				g_applyingNow = false;
				if (out.called) {
					return out;
				}
			} else if (r.kind == "souls" && t.size() == 1) {
				g_applyingNow = true;
				g_suppressUntil = Clock::now() + std::chrono::seconds(4);
				p->AsActorValueOwner()->ModActorValue(RE::ACTOR_VALUE_MODIFIER::kPermanent, RE::ActorValue::kDragonSouls, static_cast<float>(std::atoi(t[0].c_str())));  // (as Coop.cpp's soul)
				g_applyingNow = false;
				return { true, true, 0 };
			}
			out.called = Apply(r);  // (a removal is the engine's own; a leveled or form list, and every other kind, a script call)
			return out;
		}

		// Whether what a non-fungible grant leaves is there (items, gold and souls are spent and can't be checked).
		// nullopt: not checkable.
		std::optional<bool> Holds(const Rec& r)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			const auto t = Words(r.args);
			if (!p || t.empty()) {
				return std::nullopt;
			}
			const auto local = Local(Hex(t[0]));
			if (!local) {
				return std::nullopt;
			}
			if (r.kind == "word" && t.size() == 2 && t[1] == "teach") {
				auto* w = RE::TESForm::LookupByID<RE::TESWordOfPower>(local);
				return w ? std::optional<bool>(w->GetKnown()) : std::nullopt;
			}
			if (r.kind == "shout") {
				auto* s = RE::TESForm::LookupByID<RE::TESShout>(local);
				return s ? std::optional<bool>(p->HasShout(s)) : std::nullopt;
			}
			if (r.kind == "spell") {
				auto* s = RE::TESForm::LookupByID<RE::SpellItem>(local);
				return s ? std::optional<bool>(p->HasSpell(s)) : std::nullopt;
			}
			if (r.kind == "perk") {
				auto* s = RE::TESForm::LookupByID<RE::BGSPerk>(local);
				return s ? std::optional<bool>(p->HasPerk(s)) : std::nullopt;
			}
			if (r.kind == "faction" && t.size() == 2 && std::atoi(t[1].c_str()) >= 0) {
				auto* f = RE::TESForm::LookupByID<RE::TESFaction>(local);
				return f ? std::optional<bool>(p->GetFactionRank(f, true) >= std::atoi(t[1].c_str())) : std::nullopt;
			}
			return std::nullopt;
		}

		// (r994) Whether a grant just given is there. nullopt: it can't be told, so the call itself is what is acknowledged: gold (the party's
		// share is docked, and it is spent, at once; the engine's add was counted as it ran), souls (as spent), a removal (done as it was called), a list the
		// script draws from (what it drew is not told), an unlocked word (which flag marks it is not confirmed).
		std::optional<bool> There(const Pending& a_p)
		{
			const auto& r = a_p.in.rec;
			const auto  t = Words(r.args);
			auto*       p = RE::PlayerCharacter::GetSingleton();
			if (!p || t.empty()) {
				return std::nullopt;
			}
			const auto local = Local(Hex(t[0]));
			if (r.kind == "item") {
				auto* obj = script::Countable(local);
				if (!obj || t.size() != 2 || std::atoi(t[1].c_str()) <= 0 || (local == kGold && a_p.remembered)) {
					return std::nullopt;
				}
				return script::HeldBy(p, obj) > a_p.before;
			}
			if (r.kind == "faction" && t.size() == 2 && std::atoi(t[1].c_str()) < 0) {
				auto* f = RE::TESForm::LookupByID<RE::TESFaction>(local);
				return f ? std::optional<bool>(p->GetFactionRank(f, true) < 0) : std::nullopt;
			}
			if (r.kind == "map") {
				auto*       ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(local);
				const auto* x = ref ? ref->extraList.GetByType<RE::ExtraMapMarker>() : nullptr;
				return x && x->mapData ? std::optional<bool>(x->mapData->flags.any(RE::MapMarkerData::Flag::kVisible)) : std::nullopt;
			}
			return Holds(r);
		}

		void Remember(const std::string& a_campaign, std::uint64_t a_n, const Rec& a_rec)
		{
			std::scoped_lock l(g_lock);
			g_applied[a_campaign][a_n] = a_rec;
		}

		void Forget(const std::string& a_campaign, std::uint64_t a_n)
		{
			std::scoped_lock l(g_lock);
			if (const auto it = g_applied.find(a_campaign); it != g_applied.end()) {
				it->second.erase(a_n);
			}
		}

		bool IsPending(const std::string& a_campaign, std::uint64_t a_n)
		{
			return std::any_of(g_pending.begin(), g_pending.end(), [&](const Pending& p) { return p.in.n == a_n && p.in.campaign == a_campaign; });
		}

		// A grant is given: its record, its acknowledgement, the party's share of a gold reward, the player's line.
		void Landed(const Incoming& a_in)
		{
			Remember(a_in.campaign, a_in.n, a_in.rec);
			g_ackDue.insert(a_in.n);
			++g_appliedNow;
			if (a_in.rec.kind == "item") {  // a gold reward applied here for the first time (a replay of one this save holds never gets here): docked once
				const auto gt = Words(a_in.rec.args);
				if (gt.size() == 2 && (Local(Hex(gt[0])) == kGold || Hex(gt[0]) == kGold)) {
					loot::Quest((std::max)(0, std::atoi(gt[1].c_str())), false);
				}
			}
			const auto text = Describe(a_in.rec);
			logger::info("grants: applied grant {} from '{}' stage {}: {} [{}]{}", a_in.n, QuestName(a_in.rec.quest), a_in.rec.stage, text, a_in.rec.kind, a_in.catchUp ? " (catch-up)" : "");
			if (a_in.catchUp) {
				g_catchLines.push_back(text);
				if (const auto qn = QuestName(a_in.rec.quest); std::find(g_catchQuests.begin(), g_catchQuests.end(), qn) == g_catchQuests.end()) {
					g_catchQuests.push_back(qn);
				}
			} else {
				g_hud.push_back(std::format("The story gave you: {}", text));
			}
		}

		// (r994, GrantLands) one grant from the queue: given, then watched until it is there (Watch), or acknowledged now when that can't be told.
		void Begin(const Incoming& a_in)
		{
			const auto subject = grantrules::Subject(a_in.rec.kind, a_in.rec.args);
			if (!g_owed.May(a_in.n, subject, NowSecs())) {
				return;  // (the server sends it again)
			}
			const auto g = Give(a_in.rec);
			if (!g.called) {
				if (g_cannot.insert(a_in.n).second) {
					logger::warn("grants: grant {} ({} {}) can't be given here (a form this load order doesn't have): left owed", a_in.n, a_in.rec.kind, a_in.rec.args);
				}
				return;
			}
			Pending p{ a_in, g.before, g.sync, false, 0, Clock::now() };
			if (!There(p).has_value()) {
				g_owed.Given(a_in.n);
				Landed(a_in);
				return;
			}
			if (p.remembered) {
				Remember(a_in.campaign, a_in.n, a_in.rec);  // (a save made before the next look holds the item and its record; a reconnect reports it held)
			}
			g_pending.push_back(std::move(p));
		}

		void Watch()
		{
			for (auto it = g_pending.begin(); it != g_pending.end();) {
				const auto look = Clock::now();
				++it->frames;
				it->age += (std::min)(0.25, std::chrono::duration<double>(look - it->at).count());
				it->at = look;
				const auto there = There(*it);
				const auto fate = grantrules::Judge(there.value_or(true), it->frames, it->age);
				if (fate == grantrules::Fate::kWait) {
					++it;
					continue;
				}
				const auto p = *it;  // (Landed and Forget use our own tables only, never g_pending)
				it = g_pending.erase(it);
				if (p.again) {
					logger::info("grants: reconcile: grant {} ({}): {}", p.in.n, Describe(p.in.rec), fate == grantrules::Fate::kHeld ? "given again, held now" : "given again and still not here");
				} else if (fate == grantrules::Fate::kHeld) {
					logger::info("grants: grant {} is there ({} {}), seen {} frame(s) after the give", p.in.n, p.in.rec.kind, p.in.rec.args, p.frames);
					g_owed.Given(p.in.n);
					Landed(p.in);
				} else {
					if (p.remembered) {
						Forget(p.in.campaign, p.in.n);
					}
					const int tries = g_owed.Failed(p.in.n, grantrules::Subject(p.in.rec.kind, p.in.rec.args), NowSecs());
					logger::warn("grants: grant {} ({} {}) was given and is not here (try {}): not acknowledged, still owed", p.in.n, p.in.rec.kind, p.in.rec.args, tries);
				}
			}
		}

		std::set<std::uint64_t> AppliedNumbers(const std::string& a_campaign)
		{
			std::scoped_lock l(g_lock);
			std::set<std::uint64_t> out;
			if (auto it = g_applied.find(a_campaign); it != g_applied.end()) {
				for (const auto& [n, r] : it->second) {
					out.insert(n);
				}
			}
			return out;
		}

		bool HaveApplied(const std::string& a_campaign, std::uint64_t a_n)
		{
			std::scoped_lock l(g_lock);
			const auto       it = g_applied.find(a_campaign);
			return it != g_applied.end() && it->second.contains(a_n);
		}

		// After the catch-up: look for what every non-fungible grant of this campaign should have left; give it again if gone.
		void Reconcile()
		{
			std::map<std::uint64_t, Rec> all;
			{
				std::scoped_lock l(g_lock);
				if (auto it = g_applied.find(g_campaign); it != g_applied.end()) {
					all = it->second;
				}
			}
			int         checked = 0, fixed = 0;
			std::string detail;
			for (const auto& [n, r] : all) {
				const auto holds = Holds(r);
				if (!holds) {
					continue;
				}
				++checked;
				if (!*holds) {
					++fixed;
					const bool ok = Apply(r);
					detail += std::format("{}{}:{}", detail.empty() ? "" : ",", n, ok ? "reapplied" : "cannot");
					logger::warn("grants: reconcile: grant {} ({}) was missing here: {}", n, Describe(r), ok ? "given again" : "could not be given");
					if (ok && gates::Get().grantLands) {
						g_pending.push_back({ Incoming{ g_campaign, n, r, false }, 0, false, true, 0, Clock::now() });  // (r994: looked at again, and said)
					}
				}
			}
			g_reconciled += checked;
			g_fixed += fixed;
			logger::info("grants: reconcile: {} of {} grants held by this save checked, {} corrected{}", checked, all.size(), fixed, detail.empty() ? "" : " (" + detail + ")");
			Send("reconciled", std::format("{} {} {} {}", g_pid, checked, fixed, detail.empty() ? "-" : detail));
		}

		// --- the conversation with the server -------------------------------------------------------------------------

		void Handle(const sk::net::ModEvent& m)
		{
			const auto& n = m.name;
			const auto  t = Words(m.payload);
			if (n == "campaign" && !t.empty()) {
				g_campaign = Dec(t[0]);
				g_phase = Phase::kReady;
				g_nextHello = {};
				logger::info("grants: campaign '{}': {} grants held by this save", g_campaign, AppliedNumbers(g_campaign).size());
			} else if (const auto w = n == "grant" ? words::ParseGrant(t) : std::nullopt) {
				Incoming in;
				in.campaign = Dec(w->campaign);
				in.n = w->n;
				in.rec.quest = w->quest;
				in.rec.stage = w->stage;
				in.rec.kind = w->kind;
				in.rec.scope = w->scope;
				in.rec.args = w->args;
				in.catchUp = g_catching;
				if (IsPending(in.campaign, in.n)) {
					return;  // (r994: given, being watched: its acknowledgement is Watch's)
				}
				if (!HaveApplied(in.campaign, in.n) && std::none_of(g_queue.begin(), g_queue.end(), [&](const Incoming& q) { return q.campaign == in.campaign && q.n == in.n; })) {
					g_queue.push_back(std::move(in));
				} else if (HaveApplied(in.campaign, in.n)) {
					g_ackDue.insert(in.n);  // (a replay of one we hold: just the ack, never a second copy)
				}
			} else if (n == "grant") {
				unresolved::Payload("grants grant", m.payload);
			} else if (n == "recap" && t.size() >= 4) {
				g_catchCount = std::strtoull(t[1].c_str(), nullptr, 10);
				g_recapQuests.clear();
				std::istringstream qs(t[2]);
				for (std::string q; std::getline(qs, q, ',');) {
					g_recapQuests.push_back(Dec(q));
				}
			} else if (n == "caught-up") {
				g_catching = false;
				g_recapDue = true;
				g_reconcileAt = Clock::now() + std::chrono::seconds(3);
				g_phase = Phase::kLive;
				logger::info("grants: caught up ({} owed at the join)", t.size() >= 2 ? t[1] : "?");
			} else if (n == "captured" && t.size() >= 2) {
				const auto gseq = std::strtoull(t[0].c_str(), nullptr, 10);
				const auto num = std::strtoull(t[1].c_str(), nullptr, 10);
				const auto camp = t.size() >= 3 ? Dec(t[2]) : g_campaign;
				for (auto it = g_outbox.begin(); it != g_outbox.end(); ++it) {
					if (it->gseq == gseq) {
						Remember(camp, num, it->rec);  // our own game applied it as it happened
						++g_confirmed;
						logger::info("grants: grant {} confirmed by the server", num);
						g_outbox.erase(it);
						break;
					}
				}
			} else if (n == "refused" && t.size() >= 2) {
				const auto gseq = std::strtoull(t[0].c_str(), nullptr, 10);
				std::erase_if(g_outbox, [&](const Outgoing& o) { return o.gseq == gseq; });
				logger::warn("grants: the server refused capture {}: {}", gseq, t[1]);
			}
		}

		void ShowRecap()
		{
			std::string quests;
			for (const auto& q : g_catchQuests.empty() ? g_recapQuests : g_catchQuests) {
				quests += (quests.empty() ? "" : ", ") + q;
			}
			if (g_catchLines.empty() && g_catchCount == 0) {
				return;
			}
			g_hud.push_back(quests.empty() ? std::string("While you were away:") : std::format("While you were away: {}", quests));
			for (const auto& l : g_catchLines) {
				g_hud.push_back(l);
			}
			logger::info("grants: recap: {} ({} lines)", quests, g_catchLines.size());
			g_catchLines.clear();
			g_catchQuests.clear();
			g_catchCount = 0;
			g_recapQuests.clear();
		}
	}

	void Install()
	{
		if (!Gate()) {
			return;
		}
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESContainerChangedEvent>(&g_sinks);
			src->AddEventSink<RE::TESQuestStageEvent>(&g_sinks);
		}
		logger::info("grants: sinks installed");
	}

	void NoteFragment(const char* a_class)
	{
		if (!Gate() || !a_class || std::strncmp(a_class, "QF_", 3) != 0) {
			return;
		}
		const std::string_view cls(a_class);
		if (cls.size() < 11) {
			return;
		}
		const auto id = Hex(std::string(cls.substr(cls.size() - 8)));
		std::scoped_lock l(g_lock);
		g_fragment = { id, Clock::now() };
	}

	void OnGameLoaded()
	{
		g_reloaded = true;
		g_snapValid = false;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != kNs || !Gate()) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void Update()
	{
		if (!Gate()) {
			return;
		}
		if (!g_loaded) {
			Load();
		}
		const auto now = Clock::now();
		const auto id = net::MyId();
		if (id != g_session || g_reloaded.exchange(false)) {
			g_session = id;
			g_phase = id ? Phase::kHello : Phase::kOff;
			g_campaign.clear();
			g_catching = false;
			g_recapDue = false;
			g_readySent = {};
			g_reconcileAt = {};
			g_queue.clear();
			g_pending.clear();  // (an item among them is in g_applied: a reconnect reports it held; after a load the save says)
			g_owed.Clear();
			g_ackDue.clear();
			g_outbox.clear();
			g_snapValid = false;
			std::scoped_lock l(g_lock);
			g_inbox.clear();
		}
		if (g_phase == Phase::kOff || !InWorld()) {
			return;
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* ui = RE::UI::GetSingleton();
		const bool playing = ui && !ui->GameIsPaused();

		std::deque<sk::net::ModEvent> in;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
		}
		for (const auto& m : in) {
			Handle(m);
		}

		if (g_phase == Phase::kHello && now >= g_nextHello) {
			g_nextHello = now + std::chrono::seconds(3);
			Send("hello", g_pid);
		}
		if (g_phase == Phase::kReady && (g_readySent == Clock::time_point{} || now - g_readySent > std::chrono::seconds(6))) {
			g_readySent = now;
			g_catching = true;
			Send("loaded", std::format("{} {} {}", g_pid, Enc(g_campaign), Ranges(AppliedNumbers(g_campaign))));
			Send("ready", g_pid);
		}
		if (g_phase == Phase::kLive && playing && now >= g_nextBeat) {
			g_nextBeat = now + kHeartbeat;
			Send("tick", g_pid);
		}

		const bool lands = gates::Get().grantLands;
		if (playing) {
			Watch();
		}
		// apply what came, in ledger order, a few at a time (the HUD and the VM are not flooded). (r994) The next few wait until the last few are there.
		if (playing && !g_queue.empty() && now >= g_nextSend && g_pending.empty()) {
			g_nextSend = now + std::chrono::milliseconds(300);
			for (int k = 0; k < 4 && !g_queue.empty(); ++k) {
				auto in2 = g_queue.front();
				const auto subject = grantrules::Subject(in2.rec.kind, in2.rec.args);
				if (std::any_of(g_pending.begin(), g_pending.end(), [&](const Pending& p) { return grantrules::Subject(p.in.rec.kind, p.in.rec.args) == subject; })) {
					break;  // (r994: the same thing twice: the second after the first is there)
				}
				g_queue.pop_front();
				if (HaveApplied(in2.campaign, in2.n)) {
					g_ackDue.insert(in2.n);
					continue;
				}
				if (lands) {
					Begin(in2);
					continue;
				}
				if (!Apply(in2.rec)) {
					if (g_cannot.insert(in2.n).second) {
						logger::warn("grants: grant {} ({} {}) can't be given here (a form this load order doesn't have): left owed", in2.n, in2.rec.kind, in2.rec.args);
					}
					continue;
				}
				Landed(in2);
			}
		}
		if (!g_ackDue.empty()) {
			Send("ack", std::format("{} {}", g_pid, Ranges(g_ackDue)));
			g_ackDue.clear();
		}
		if (g_recapDue && g_queue.empty() && g_pending.empty()) {
			g_recapDue = false;
			ShowRecap();
		}
		if (g_reconcileAt != Clock::time_point{} && g_queue.empty() && g_pending.empty() && now >= g_reconcileAt) {
			g_reconcileAt = {};
			Reconcile();
		}
		if (!g_hud.empty() && now >= g_nextHud) {
			g_nextHud = now + kHudGap;
			Hud(g_hud.front());
			g_hud.pop_front();
		}

		// the authority: poll the player's state, and report what was captured until the server confirms it
		if (g_phase == Phase::kLive && Authority() && playing) {
			if (now >= g_nextPoll) {
				g_nextPoll = now + kPoll;
				Poll(player);
			}
			for (auto& o : g_outbox) {
				if (now - o.sentAt >= std::chrono::seconds(3)) {
					o.sentAt = now;
					Send("capture", std::format("{} {} {:08X} {} {} {} {}", g_pid, o.gseq, o.rec.quest, o.rec.stage, o.rec.kind, o.rec.scope, o.rec.args));
				}
			}
		}
	}

	// --- the save ---------------------------------------------------------------------------------------------------

	void Revert()
	{
		std::scoped_lock l(g_lock);
		g_applied.clear();
	}

	void Save(SKSE::SerializationInterface* a_intfc)
	{
		if (!Gate()) {
			return;
		}
		std::string blob;
		{
			std::scoped_lock l(g_lock);
			for (const auto& [camp, grants] : g_applied) {
				for (const auto& [n, r] : grants) {
					blob += std::format("{}\t{}\t{:08X}\t{}\t{}\t{}\t{}\n", Enc(camp), n, r.quest, r.stage, r.kind, r.scope, r.args);
				}
			}
		}
		a_intfc->WriteRecord(kRecordType, 1, blob.data(), static_cast<std::uint32_t>(blob.size()));
	}

	void Load(SKSE::SerializationInterface* a_intfc, std::uint32_t, std::uint32_t a_length)
	{
		if (a_length >= (1u << 26)) {
			return;
		}
		std::string blob(a_length, '\0');
		a_intfc->ReadRecordData(blob.data(), a_length);
		std::map<std::string, std::map<std::uint64_t, Rec>> loaded;
		std::istringstream                                  in(blob);
		for (std::string line; std::getline(in, line);) {
			std::vector<std::string> f;
			std::istringstream       ls(line);
			for (std::string c; std::getline(ls, c, '\t');) {
				f.push_back(c);
			}
			if (f.size() >= 7) {
				Rec r;
				r.quest = Hex(f[2]);
				r.stage = static_cast<std::uint16_t>(std::atoi(f[3].c_str()));
				r.kind = f[4];
				r.scope = f[5];
				r.args = f[6];
				loaded[Dec(f[0])][std::strtoull(f[1].c_str(), nullptr, 10)] = std::move(r);
			}
		}
		std::scoped_lock l(g_lock);
		g_applied = std::move(loaded);
	}

	std::string Summary()
	{
		std::scoped_lock l(g_lock);
		std::size_t      held = 0;
		for (const auto& [c, g] : g_applied) {
			held += g.size();
		}
		return std::format("grants: gate {}, phase {}, session {}, campaign '{}', authority {}; captured {} confirmed {} dropped {} (outbox {}); applied {} (queue {}), holds {} across {} campaigns; reconciled {} fixed {}; pid {}",
			Gate(), static_cast<int>(g_phase), g_session, g_campaign, Authority(), g_captured, g_confirmed, g_dropped, g_outbox.size(), g_appliedNow, g_queue.size(), held, g_applied.size(),
			g_reconciled, g_fixed, g_pid);
	}

	void Dev(const std::string& a_args)
	{
		if (a_args == "words") {
			std::string out;
			if (auto* dh = RE::TESDataHandler::GetSingleton()) {
				for (auto* w : dh->GetFormArray<RE::TESWordOfPower>()) {
					if (w && (w->GetFormFlags() & (kWordKnown | UnlockBits()))) {
						out += std::format("{:08X} {} flags {:08X}; ", w->GetFormID(), w->GetName(), w->GetFormFlags());
					}
				}
			}
			logger::info("console: grants words: {}", out.empty() ? "none known" : out);
		} else if (a_args == "held") {
			std::scoped_lock l(g_lock);
			for (const auto& [c, g] : g_applied) {
				for (const auto& [n, r] : g) {
					logger::info("console: grants held: '{}' #{} {} {} ({}) from {:08X} stage {}", c, n, r.kind, r.args, r.scope, r.quest, r.stage);
				}
			}
			logger::info("console: grants held: end");
		} else if (a_args.rfind("stage ", 0) == 0) {
			// "!grants stage <quest local hex> <stage>": note a stage as if the engine had reported it (fixtures; the real event is what normally does this)
			std::istringstream ss(a_args.substr(6));
			std::string        q;
			int                s = 0;
			ss >> q >> s;
			std::scoped_lock l(g_lock);
			g_stageNote = { Hex(q), static_cast<std::uint16_t>(s), Clock::now() };
			g_lastStage[Hex(q)] = static_cast<std::uint16_t>(s);
			logger::info("console: grants: noted stage {} of {:08X}", s, Hex(q));
		} else if (a_args.rfind("give ", 0) == 0 || a_args.rfind("teach ", 0) == 0 || a_args.rfind("unlock ", 0) == 0) {
			// Fixtures: "!grants give <form hex> <n>" (a Papyrus AddItem on the player), "!grants teach|unlock <word hex>" (Game.TeachWord/UnlockWord).
			// The same natives a quest script calls, run directly (the !papyrus bridge only runs when the server runs the quests).
			std::istringstream ss(a_args);
			std::string        verb, form;
			int                n = 1;
			ss >> verb >> form >> n;
			bool ok = false;
			if (verb == "give") {
				if (const auto a = gates::Get().grantLands ? script::AddNow(Hex(form), n) : std::nullopt) {
					ok = a->after >= a->before + n;
				} else {
					ok = CallOn(RE::PlayerCharacter::GetSingleton(), "AddItem", { Fm(Hex(form)), I(n), B(false) });
				}
			} else {
				ok = CallStatic("Game", verb == "teach" ? "TeachWord" : "UnlockWord", { Fm(Hex(form)) });
			}
			logger::info("console: grants {} {:08X}: {}", verb, Hex(form), ok ? "dispatched" : "NOT dispatched");
		} else {
			logger::info("console: {}", Summary());
		}
	}
}
