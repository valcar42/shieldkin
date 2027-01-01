#include "Errands.h"

#include "Gates.h"
#include "Net.h"
#include "NewRun.h"
#include "Quests.h"
#include "ScriptArgs.h"

#include <chrono>
#include <cmath>
#include <ctime>
#include <deque>
#include <fstream>
#include <map>
#include <mutex>
#include <random>
#include <set>
#include <sstream>

#undef GetObject  // windows.h maps it to GetObjectA

namespace shieldkin::errands
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		constexpr const char* kIni = "Data/SKSE/Plugins/ShieldKin.ini";
		constexpr const char* kList = "Data/SKSE/Plugins/ShieldKinErrands.txt";
		constexpr const char* kIdFile = "Data/SKSE/Plugins/ShieldKin-errands-id.txt";
		constexpr const char* kPaidFile = "Data/SKSE/Plugins/ShieldKin-errands-paid.txt";
		constexpr const char* kRecord = "Data/SKSE/Plugins/ShieldKin-errands.log";
		constexpr const char* kNs = "shieldkin.errands";
		constexpr auto        kVerdictWait = std::chrono::seconds(6);
		constexpr auto        kStepWait = std::chrono::seconds(8);
		constexpr auto        kHeartbeat = std::chrono::seconds(5);

		struct Settings
		{
			bool        skip{ true };
			std::string offer{ "prompt" };  // prompt | auto | off
			std::string reward{ "each" };   // each | one | none
			float       cooldown{ 1.0f };
		};

		struct Fx
		{
			std::vector<std::string> a;  // gold N | gold-by-level B:V,... | gold-of-alias A F | item FORM N | skill NAME N | ...
		};

		struct Frag
		{
			RE::FormID  info{};  // the topic info (as the server numbers it)
			std::string script, begin, end;
			std::vector<int> aliases;  // who the speaker is, for this topic
		};

		struct Op
		{
			bool             info{ false };
			int              stage{ 0 };  // a stage op: set it; an info op: the stage speaking the topic sets
			int              requires_{ 0 };
			std::vector<Frag> frags;
			std::vector<int> aliases;  // who the speaker may be: the first of these the quest has filled
		};

		struct Errand
		{
			RE::FormID       form{};
			std::string      edid;
			long             estimate{};
			int              done{};
			bool             stops{ false };
			std::vector<int> needs;  // quest-object aliases the player must hold (a reward worth their value, an item taken)
			std::vector<Op>  ops;
			std::vector<Fx>  reward;  // what the errand pays, for the prompt and for the party members' share
			std::vector<Fx>  handIn;  // what the turn-in topic does besides setting the stage (its script can't be run from outside a conversation)
		};

		std::mutex                    g_lock;
		std::deque<sk::net::ModEvent> g_inbox;  // from the net thread
		bool                          g_loaded = false;
		Settings                      g_set;
		std::string                   g_pid;
		std::vector<Errand>           g_errands;
		std::map<RE::FormID, std::string> g_notYet;  // errands the list says can't be skipped yet, and why
		std::set<RE::FormID>          g_seen;        // quests offered (or running when we first looked); cleared when the quest stops or a save loads
		std::set<RE::FormID>          g_told;        // quests we said "not skippable yet" / "cooling down" about, once
		std::map<RE::FormID, std::uint16_t> g_lastStage;  // a quest whose stage falls back has started again (a radiant cycles to its next instance)
		std::map<RE::FormID, std::time_t> g_started;  // when we first saw each running errand: its instance
		std::set<std::string>         g_paid;        // owed rewards already applied (survives a crash between applying and acknowledging)
		bool                          g_baseline = false;
		Clock::time_point             g_next = Clock::now(), g_last = Clock::now(), g_lastBeat = Clock::now();
		double                        g_remaining = 0;  // the party's cooldown left, as the server last said, counted down while we play
		int                           g_skips = 0, g_rewards = 0, g_offers = 0, g_reqs = 0;

		enum class Phase { kIdle, kAsking, kShowing, kWaiting, kWalking, kSettling };
		struct Job
		{
			const Errand*     e{};
			RE::FormID        quest{};
			Phase             phase{ Phase::kIdle };
			Clock::time_point until{}, stepUntil{};
			std::string       req, inst, mode;
			long              secs{};
			std::size_t       op{ 0 };
			bool              opStarted{ false };
			bool              reachedDone{ false };
			int               goldBefore{};
			int               boxChoice{ -1 };
		};
		Job                 g_job;
		std::atomic<int>    g_choice{ -1 };  // the box's answer (game thread): 0 play it, 1 complete now
		RE::MessageBoxData* g_box = nullptr;

		RE::FormID Local(RE::FormID a_server)
		{
			const auto l = quests::ToLocal(a_server);
			return l ? l : a_server;
		}

		std::string MinSecText(long a_seconds)
		{
			a_seconds = (std::max)(0L, a_seconds);
			return std::format("{}:{:02}", a_seconds / 60, a_seconds % 60);
		}

		void Hud(const std::string& a_text)
		{
			RE::SendHUDMessage::ShowHUDMessage(a_text.c_str());
		}

		void Record(const std::string& a_line)
		{
			logger::info("errands: {}", a_line);
			std::ofstream f(kRecord, std::ios::app);
			if (f) {
				const auto t = std::time(nullptr);
				char       buf[32]{};
				std::strftime(buf, sizeof buf, "%Y-%m-%d %H:%M:%S", std::localtime(&t));
				f << buf << ' ' << a_line << '\n';
			}
		}

		// --- the list ---------------------------------------------------------------------------------------------

		std::vector<std::string> Split(const std::string& a_s, char a_c)
		{
			std::vector<std::string> out;
			std::string              cur;
			std::istringstream       ss(a_s);
			while (std::getline(ss, cur, a_c)) {
				out.push_back(cur);
			}
			return out;
		}

		RE::FormID Hex(const std::string& a_s)
		{
			return static_cast<RE::FormID>(std::strtoul(a_s.c_str(), nullptr, 16));
		}

		Op ParseOp(const std::string& a_t)
		{
			Op op;
			if (a_t.rfind("s:", 0) == 0) {
				op.stage = std::atoi(a_t.c_str() + 2);
				return op;
			}
			op.info = true;
			const auto at = a_t.rfind('@');
			if (at == std::string::npos) {
				return op;
			}
			for (const auto& c : Split(a_t.substr(2, at - 2), ',')) {
				const auto f = Split(c, '/');
				if (f.size() >= 4) {
					Frag fr{ Hex(f[0]), f[1], f[2] == "-" ? "" : f[2], f[3] == "-" ? "" : f[3], {} };
					if (f.size() >= 5 && f[4] != "-") {
						for (const auto& al : Split(f[4], '+')) {
							fr.aliases.push_back(std::atoi(al.c_str()));
						}
					}
					op.frags.push_back(std::move(fr));
				}
			}
			const auto r = Split(a_t.substr(at + 1), ':');
			if (r.size() >= 3) {
				op.requires_ = std::atoi(r[0].c_str());
				op.stage = std::atoi(r[1].c_str());
				for (const auto& al : Split(r[2], ',')) {
					if (al != "-") {
						op.aliases.push_back(std::atoi(al.c_str()));
					}
				}
			}
			return op;
		}

		void LoadList()
		{
			std::ifstream in(kList);
			std::string   line;
			while (std::getline(in, line)) {
				if (line.empty() || line[0] == '#') {
					continue;
				}
				std::istringstream ss(line);
				std::string        kind, form;
				ss >> kind >> form;
				const auto id = Hex(form);
				if (kind == "E") {
					Errand      e;
					std::string needs;
					int         stops = 0;
					e.form = id;
					ss >> e.edid >> e.estimate >> e.done >> stops >> needs;
					e.stops = stops != 0;
					for (const auto& n : Split(needs, ',')) {
						if (n != "-") {
							e.needs.push_back(std::atoi(n.c_str()));
						}
					}
					g_errands.push_back(std::move(e));
				} else if (kind == "N") {
					std::string edid, why;
					ss >> edid >> why;
					std::replace(why.begin(), why.end(), '_', ' ');
					g_notYet[id] = edid + ": " + why;
				} else if (!g_errands.empty()) {
					auto it = std::find_if(g_errands.begin(), g_errands.end(), [&](const Errand& e) { return e.form == id; });
					if (it == g_errands.end()) {
						continue;
					}
					if (kind == "P") {
						for (std::string w; ss >> w;) {
							it->ops.push_back(ParseOp(w));
						}
					} else if (kind == "R") {
						Fx fx;
						for (std::string w; ss >> w;) {
							fx.a.push_back(w);
						}
						it->handIn.push_back(std::move(fx));
					} else if (kind == "G") {
						Fx fx;
						for (std::string w; ss >> w;) {
							fx.a.push_back(w);
						}
						it->reward.push_back(std::move(fx));
					}
				}
			}
		}

		std::string RandomId()
		{
			std::random_device rd;
			std::mt19937_64    g((static_cast<std::uint64_t>(rd()) << 32) ^ rd() ^ static_cast<std::uint64_t>(std::time(nullptr)));
			return std::format("{:016x}", g());
		}

		void Load()
		{
			g_loaded = true;
			char buf[64];
			g_set.skip = GetPrivateProfileIntA("Errands", "Skip", 1, kIni) != 0;
			GetPrivateProfileStringA("Errands", "Offer", "prompt", buf, sizeof buf, kIni);
			g_set.offer = buf;
			GetPrivateProfileStringA("Errands", "Reward", "each", buf, sizeof buf, kIni);
			g_set.reward = std::string(buf) == "one" ? "one" : std::string(buf) == "none" ? "none" : "each";
			GetPrivateProfileStringA("Errands", "Cooldown", "1.0", buf, sizeof buf, kIni);
			g_set.cooldown = (std::max)(0.0f, static_cast<float>(std::atof(buf)));
			{
				std::ifstream f(kIdFile);
				std::getline(f, g_pid);
				if (g_pid.size() < 8) {
					g_pid = RandomId();
					std::ofstream o(kIdFile);
					o << g_pid << '\n';
				}
			}
			{
				std::ifstream f(kPaidFile);
				for (std::string l; std::getline(f, l);) {
					g_paid.insert(l);
				}
			}
			LoadList();
			logger::info("errands: skip {}, offer {}, reward {}, cooldown x{:.2f}; {} skippable errands, {} not yet, from {}", g_set.skip, g_set.offer, g_set.reward,
				g_set.cooldown, g_errands.size(), g_notYet.size(), kList);
		}

		// --- Papyrus --------------------------------------------------------------------------------------------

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
		Arg B(bool v) { Arg a; a.k = Arg::K::kBool; a.i = v; return a; }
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

		// An errand's item or gold to our player. (r994) The engine's own add, at once and counted; a leveled or form list, and
		// GrantLands=0, are the script's AddItem as before.
		void GiveItem(RE::TESForm* a_player, RE::FormID a_item, int a_n)
		{
			if (gates::Get().grantLands) {
				if (const auto r = script::AddNow(a_item, a_n)) {
					if (r->after < r->before + a_n) {
						logger::warn("errands: {:08X} x{} did not reach our player's pack: held {} -> {}", a_item, a_n, r->before, r->after);
					}
					return;
				}
			}
			CallOn(a_player, "AddItem", { Fm(a_item), I(a_n), B(false) });
		}

		bool StageDone(RE::TESQuest* a_quest, int a_stage)
		{
			if (a_quest->executedStages) {
				for (const auto& st : *a_quest->executedStages) {
					if (st.data.index == a_stage) {
						return true;
					}
				}
			}
			return false;
		}

		// A stage the game has recorded as done, or that the quest has moved on to (a quest's executed-stage list is not always filled).
		bool Reached(RE::TESQuest* a_quest, int a_stage)
		{
			return StageDone(a_quest, a_stage) || a_quest->GetCurrentStageID() >= a_stage;
		}

		RE::TESObjectREFR* AliasRef(RE::TESQuest* a_quest, int a_alias)
		{
			auto h = a_quest->GetAliasedRef(static_cast<std::uint32_t>(a_alias));
			return h.get().get();
		}

		// The game's dialogue conditions for a topic with the speaker and the player (an item's `OR` joins it to the next).
		bool ConditionsPass(RE::TESTopicInfo* a_info, RE::TESObjectREFR* a_speaker, RE::PlayerCharacter* a_player, RE::TESQuest* a_quest)
		{
			RE::ConditionCheckParams params(a_speaker, a_player);
			params.quest = a_quest;
			bool group = false;
			for (auto* item = a_info->objConditions.head; item; item = item->next) {
				group = group || item->IsTrue(params);
				if (!item->data.flags.isOR) {
					if (!group) {
						return false;
					}
					group = false;
				}
			}
			return true;
		}

		// --- rewards ---------------------------------------------------------------------------------------------

		long GoldBy(const std::string& a_table, int a_level)
		{
			long last = 0;
			for (const auto& e : Split(a_table, ',')) {
				const auto colon = e.find(':');
				if (colon == std::string::npos) {
					continue;
				}
				last = std::atol(e.substr(colon + 1).c_str());
				if (a_level < std::atoi(e.substr(0, colon).c_str())) {
					return last;
				}
			}
			return last;
		}

		std::string RewardText(const Errand& a_e)
		{
			std::string out;
			const auto  add = [&](const std::string& s) { out += (out.empty() ? "" : ", ") + s; };
			for (const auto& fx : a_e.reward) {
				if (fx.a.empty()) {
					continue;
				}
				if (fx.a[0] == "gold" && fx.a.size() > 1) {
					add(fx.a[1] + " gold");
				} else if (fx.a[0] == "gold-by-level" && fx.a.size() > 1) {
					auto* p = RE::PlayerCharacter::GetSingleton();
					add(std::format("{} gold", GoldBy(fx.a[1], p ? p->GetLevel() : 1)));
				} else if (fx.a[0] == "gold-of-alias") {
					add("gold for the item");
				} else if (fx.a[0] == "item" && fx.a.size() > 2) {
					auto* f = RE::TESForm::LookupByID(Local(Hex(fx.a[1])));
					const char* n = f ? f->GetName() : nullptr;
					add(n && *n ? std::string(n) : std::string("a reward"));
				}
			}
			return out.empty() ? std::string("the reward") : out;
		}

		// A party member's share of a skipped errand (they never had the quest): its gold and items, exactly once.
		void PayShare(const Errand& a_e)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!player) {
				return;
			}
			for (const auto& fx : a_e.reward) {
				if (fx.a.empty()) {
					continue;
				}
				long n = 0;
				if (fx.a[0] == "gold" && fx.a.size() > 1) {
					n = std::atol(fx.a[1].c_str());
				} else if (fx.a[0] == "gold-by-level" && fx.a.size() > 1) {
					n = GoldBy(fx.a[1], player->GetLevel());
				}
				if (n > 0) {
					GiveItem(player, 0x0000000F, static_cast<int>(n));
				} else if (fx.a[0] == "item" && fx.a.size() > 2) {
					GiveItem(player, Local(Hex(fx.a[1])), (std::max)(1, std::atoi(fx.a[2].c_str())));
				}
			}
		}

		// The turn-in topic's own effects, as the real hand-in does them: the topic's script is bound only while a conversation
		// plays, so what the recipe found in it (rewards, XP, a stat, a relationship, goods taken) is replayed here by hand.
		void ApplyHandIn(const Errand& a_e, RE::TESObjectREFR* a_giver, RE::PlayerCharacter* a_player, RE::TESQuest* a_quest)
		{
			for (const auto& fx : a_e.handIn) {
				if (fx.a.empty()) {
					continue;
				}
				const auto& k = fx.a[0];
				const auto  arg = [&](std::size_t n) -> std::string { return n < fx.a.size() ? fx.a[n] : std::string(); };
				if (k == "gold") {
					GiveItem(a_player, 0x0000000F, std::atoi(arg(1).c_str()));
				} else if (k == "item") {
					GiveItem(a_player, Local(Hex(arg(1))), (std::max)(1, std::atoi(arg(2).c_str())));
				} else if (k == "take") {
					auto* base = RE::TESForm::LookupByID<RE::TESBoundObject>(Local(Hex(arg(1))));
					if (base) {
						auto inv = a_player->GetInventory([base](RE::TESBoundObject& o) { return &o == base; });
						const auto it = inv.find(base);
						const int  held = it != inv.end() ? it->second.first : 0;
						if (held > 0) {
							a_player->RemoveItem(base, (std::min)(held, (std::max)(1, std::atoi(arg(2).c_str()))), RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
						}
					}
				} else if (k == "take-alias") {
					auto* ref = AliasRef(a_quest, std::atoi(arg(1).c_str()));
					auto* base = ref ? ref->GetBaseObject() : nullptr;
					if (base) {
						a_player->RemoveItem(base, 1, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
					}
				} else if (k == "skill") {
					auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
					Arg   name; name.k = Arg::K::kString; name.s = arg(2 - 1);
					Arg   amt; amt.k = Arg::K::kFloat; amt.f = static_cast<float>(std::atof(arg(3 - 1).c_str()));
					Args                                                   args({ name, amt });
					RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor> none = RE::make_smart<Done>();
					if (vm) {
						vm->DispatchStaticCall("Game", "AdvanceSkill", &args, none);
					}
				} else if (k == "stat") {
					auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
					Arg   name; name.k = Arg::K::kString; name.s = arg(1);
					Args                                                   args({ name, I(std::atoi(arg(2).c_str())) });
					RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor> none = RE::make_smart<Done>();
					if (vm) {
						vm->DispatchStaticCall("Game", "IncrementStat", &args, none);
					}
				} else if (k == "global") {
					if (auto* g = RE::TESForm::LookupByID<RE::TESGlobal>(Local(Hex(arg(1))))) {
						const float v = static_cast<float>(std::atof(arg(3).c_str()));
						g->value = arg(2) == "mod" ? g->value + v : v;
					}
				} else if (k == "relation" && a_giver) {
					CallOn(a_giver, "SetRelationshipRank", { Fm(0x14), I(std::atoi(arg(1).c_str())) });
				} else if (k == "rank") {
					RE::TESObjectREFR* who = arg(3) == "player" ? static_cast<RE::TESObjectREFR*>(a_player) : a_giver;
					if (who) {
						CallOn(who, "AddToFaction", { Fm(Local(Hex(arg(1)))) });
						if (std::atoi(arg(2).c_str()) > 0) {
							CallOn(who, "SetFactionRank", { Fm(Local(Hex(arg(1)))), I(std::atoi(arg(2).c_str())) });
						}
					}
				}
			}
			logger::info("errands: {}: hand-in effects applied ({})", a_e.edid, a_e.handIn.size());
		}

		// Reward=none: the errand is complete and nobody is paid, so what the quest paid in gold is taken back.
		void TakeBackGold(const Errand& a_e, RE::PlayerCharacter* a_player, int a_before)
		{
			const int gained = a_player->GetGoldAmount() - a_before;
			if (gained > 0) {
				if (auto* gold = RE::TESForm::LookupByID<RE::TESBoundObject>(0x0000000F)) {
					a_player->RemoveItem(gold, gained, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
					logger::info("errands: {}: Reward=none, took back {} gold", a_e.edid, gained);
				}
			}
		}

		// --- the offer -------------------------------------------------------------------------------------------

		class Clicked : public RE::IMessageBoxCallback
		{
		public:
			void Run(std::uint8_t a_button) override
			{
				g_box = nullptr;
				g_choice = a_button == 1 ? 1 : 0;  // anything but "Complete now" (the other button, or cancelling) is "Play it"
			}
		};

		void Send(const char* a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		long CooldownSecs(const Errand& a_e)
		{
			return g_set.cooldown > 0 ? std::lround(static_cast<double>(a_e.estimate) * g_set.cooldown) : 0;
		}

		void ShowBox(const Errand& a_e, RE::TESQuest* a_quest)
		{
			auto* box = RE::UIMessageDataFactory::Create<RE::MessageBoxData>();
			if (!box) {
				return;
			}
			const std::string who = g_set.reward == "each" ? "each player gets it" : g_set.reward == "one" ? "only you get it" : "no reward is paid";
			const std::string body = std::format("{}\n\nComplete now: {} ({}). Party skip cooldown {}.", a_quest->GetName(), RewardText(a_e), who, MinSecText(CooldownSecs(a_e)));
			box->bodyText = body.c_str();
			box->buttonText.push_back("Play it");
			box->buttonText.push_back("Complete now");
			box->callback = RE::make_smart<Clicked>();
			box->isCancellable = true;  // cancelling means "Play it"
			box->verticalButtons = true;
			g_choice = -1;
			RE::MessageBoxMenu::QueueMessage(box);  // the engine's own queue, as the party vote does
			g_box = box;
			++g_offers;
			logger::info("errands: offered '{}' ({}): {}", a_quest->GetName(), a_e.edid, body);
		}

		bool MenuBusy()
		{
			auto* ui = RE::UI::GetSingleton();
			return !ui || ui->GameIsPaused() || ui->IsMenuOpen(RE::MessageBoxMenu::MENU_NAME) || ui->IsMenuOpen(RE::DialogueMenu::MENU_NAME) ||
			       ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) || ui->IsMenuOpen(RE::MainMenu::MENU_NAME) || ui->IsMenuOpen(RE::JournalMenu::MENU_NAME) ||
			       ui->IsMenuOpen(RE::BarterMenu::MENU_NAME) || ui->IsMenuOpen(RE::ContainerMenu::MENU_NAME) || ui->IsMenuOpen(RE::InventoryMenu::MENU_NAME) ||
			       ui->IsMenuOpen(RE::MapMenu::MENU_NAME) || ui->IsMenuOpen(RE::TweenMenu::MENU_NAME);
		}

		// Never offered in combat, bleedout, a ragdoll, riding (a horse or a carriage), or while the controls are taken.
		bool Calm(RE::PlayerCharacter* a_player)
		{
			return !MenuBusy() && !a_player->IsInCombat() && !a_player->AsActorState()->IsBleedingOut() && !a_player->IsInRagdollState() && !a_player->IsOnMount() &&
			       !a_player->AsActorState()->IsSitting() && quests::MovementEnabled();
		}

		bool Active(const Errand& a_e, RE::TESQuest*& a_q)
		{
			a_q = RE::TESForm::LookupByID<RE::TESQuest>(Local(a_e.form));
			return a_q && a_q->IsRunning() && !a_q->IsCompleted() && a_q->GetCurrentStageID() > 0;
		}

		void Finish(const std::string& a_why)
		{
			logger::info("errands: {} ({})", g_job.e ? g_job.e->edid : "-", a_why);
			g_job = Job{};
		}

		// --- the skip --------------------------------------------------------------------------------------------

		// Before anything changes: the speaker is there, and what the reward is worth is in the player's hands.
		bool Preflight(const Errand& a_e, RE::TESQuest* a_quest, std::string& a_why)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			for (const auto& op : a_e.ops) {
				if (!op.info || Reached(a_quest, op.stage)) {
					continue;
				}
				bool any = false;
				for (const int al : op.aliases) {
					any = any || AliasRef(a_quest, al);
				}
				if (!any) {
					a_why = "the quest giver isn't there (their alias is empty)";
					return false;
				}
			}
			for (const int al : a_e.needs) {
				auto* ref = AliasRef(a_quest, al);
				auto* base = ref ? ref->GetBaseObject() : nullptr;
				bool  held = false;
				if (base) {
					auto inv = player->GetInventory([base](RE::TESBoundObject& o) { return &o == base; });
					const auto it = inv.find(base);
					held = it != inv.end() && it->second.first > 0;
				}
				if (!held) {
					a_why = "you don't have what this errand asks for";
					return false;
				}
			}
			return true;
		}

		void Request()
		{
			const long secs = CooldownSecs(*g_job.e);
			g_job.secs = secs;
			g_job.req = std::format("{}-{:x}", g_pid.substr(0, 6), ++g_reqs + static_cast<int>(std::time(nullptr) & 0xFFFFF));
			g_job.inst = std::format("{:x}-{}", g_job.quest, g_started[g_job.quest]);
			g_job.mode = g_set.reward;
			std::string why;
			if (!Preflight(*g_job.e, RE::TESForm::LookupByID<RE::TESQuest>(Local(g_job.e->form)), why)) {
				Hud(std::format("Errand skip: {}", why));
				return Finish("not skipped: " + why);
			}
			if (net::Enabled()) {
				if (net::MyId() == 0) {
					Hud("Errand skip: not connected to the server, so not skipped");
					return Finish("not skipped: not joined");  // fails closed
				}
				Send("skip", std::format("{} {} {:08X} {} {} {}", g_pid, g_job.req, g_job.e->form, g_job.inst, secs, g_job.mode));
				g_job.phase = Phase::kWaiting;
				g_job.until = Clock::now() + kVerdictWait;
			} else {  // no multiplayer here: this game keeps its own cooldown
				if (g_remaining > 0) {
					Hud(std::format("Errand skip available in {}", MinSecText(static_cast<long>(g_remaining))));
					return Finish("cooling down");
				}
				g_remaining = static_cast<double>(secs);
				g_job.phase = Phase::kWalking;
				g_job.until = Clock::now();
			}
		}

		void Abort(const std::string& a_why)
		{
			Hud("Errand skip stopped: " + a_why + ". The quest is as the game left it.");
			if (net::Enabled() && net::MyId() != 0 && !g_job.req.empty()) {
				Send("cancel", std::format("{} {}", g_pid, g_job.req));  // nothing was paid: the party gets its cooldown and the errand back
			}
			Finish("aborted: " + a_why);
		}

		// One step of the walk per frame: set a stage or speak the hand-in topic, then wait for the game to record that stage done.
		void Walk()
		{
			auto& j = g_job;
			auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(Local(j.e->form));
			auto* player = RE::PlayerCharacter::GetSingleton();
			const auto now = Clock::now();
			if (!quest || !player) {
				return Abort("the quest is gone");
			}
			if (now < j.until) {
				return;
			}
			if (j.op == 0 && !j.opStarted) {
				j.goldBefore = player->GetGoldAmount();
			}
			if (j.op >= j.e->ops.size()) {
				j.reachedDone = Reached(quest, j.e->done);
				j.phase = Phase::kSettling;
				j.until = now + std::chrono::milliseconds(1500);
				return;
			}
			const Op& op = j.e->ops[j.op];
			if (Reached(quest, op.stage)) {
				++j.op;
				j.opStarted = false;
				return;
			}
			if (!j.opStarted) {
				j.opStarted = true;
				j.stepUntil = now + kStepWait;
				if (!op.info) {
					logger::info("errands: {}: SetStage {}", j.e->edid, op.stage);
					CallOn(quest, "SetStage", { I(op.stage) });
					return;
				}
				// The topic that fits: its own speaker alias is filled, and the game's dialogue conditions pass for that speaker
				// (the first whose alias is filled, if none pass: the conditions of a topic can include things only a live
				// conversation has, so this is logged).
				const Frag*        pick = nullptr;
				RE::TESObjectREFR* giver = nullptr;
				const Frag*        fallback = nullptr;
				RE::TESObjectREFR* fallbackGiver = nullptr;
				for (const auto& f : op.frags) {
					RE::TESObjectREFR* who = nullptr;
					for (const int al : f.aliases) {
						if (!who) {
							who = AliasRef(quest, al);
						}
					}
					auto* info = RE::TESForm::LookupByID<RE::TESTopicInfo>(Local(f.info));
					if (!info || !who) {
						continue;
					}
					if (!fallback) {
						fallback = &f;
						fallbackGiver = who;
					}
					if (ConditionsPass(info, who, player, quest)) {
						pick = &f;
						giver = who;
						break;
					}
				}
				if (!pick && fallback) {
					logger::warn("errands: {}: no topic's conditions pass for its speaker; speaking {:08X}", j.e->edid, Local(fallback->info));
					pick = fallback;
					giver = fallbackGiver;
				}
				if (!pick) {
					return Abort("no hand-in topic fits the quest giver right now");
				}
				logger::info("errands: {}: hand-in by topic {:08X}, speaker {:08X}", j.e->edid, Local(pick->info), giver->GetFormID());
				CallOn(quest, "SetStage", { I(op.stage) });   // what the topic sets (its quest-stage fragment runs: rewards, counters, the radiant manager)
				ApplyHandIn(*j.e, giver, player, quest);
				return;
			}
			if (now > j.stepUntil) {
				return Abort(std::format("stage {} didn't happen", op.stage));
			}
		}

		void Settle()
		{
			auto& j = g_job;
			auto* quest = RE::TESForm::LookupByID<RE::TESQuest>(Local(j.e->form));
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!quest || !player || Clock::now() < j.until) {
				return;
			}
			// the way the real hand-in leaves a radiant: stopped, when its last stage stops it (a radiant manager may already have
			// started the next instance of the same quest: its stage is back at the start)
			if (j.e->stops && quest->IsRunning() && quest->GetCurrentStageID() >= j.e->done) {
				quest->Stop();
				logger::info("errands: {}: stopped (its done stage stops it)", j.e->edid);
			}
			if (j.mode == "none") {
				TakeBackGold(*j.e, player, j.goldBefore);
			}
			++g_skips;
			const std::string text = RewardText(*j.e);
			Hud(std::format("Errand skipped: {}", quest->GetName()));
			const char* state = !j.reachedDone ? "done stage NOT reached" : quest->IsCompleted() ? "complete" : quest->GetCurrentStageID() < j.e->done ? "done stage reached, the next instance started" : "done stage reached";
			Record(std::format("skipped {} '{}' reward [{}] mode {} cooldown {} gold {}->{} quest {}", j.e->edid, quest->GetName(), text, j.mode, MinSecText(j.secs), j.goldBefore,
				player->GetGoldAmount(), state));
			if (net::Enabled() && net::MyId() != 0) {
				Send("done", std::format("{} {}", g_pid, j.req));
			}
			if (quest->IsRunning() && quest->GetCurrentStageID() < j.e->done) {   // the radiant started its next instance already: a new errand
				g_seen.erase(quest->GetFormID());
				g_told.erase(quest->GetFormID());
				g_started.erase(quest->GetFormID());
				g_lastStage.erase(quest->GetFormID());
			}
			Finish(std::format("skipped; {}; {}; gold {}", state, quest->IsRunning() ? "running" : "stopped", player->GetGoldAmount()));
		}

		void Handle(const sk::net::ModEvent& a_m)
		{
			const auto&        n = a_m.name;
			std::istringstream ss(a_m.payload);
			if (n == "cooldown") {
				double left = 0;
				ss >> left;
				g_remaining = left;
				if (g_job.phase == Phase::kAsking) {
					g_job.until = Clock::now();
				}
			} else if (n == "denied") {
				std::string req, q, why;
				double      left = 0;
				ss >> req >> q >> why >> left;
				if (why == "cooldown") {
					g_remaining = left;
				}
				if (g_job.phase == Phase::kWaiting && g_job.req == req) {
					Hud(why == "already" ? std::string("That errand was already skipped.") : std::format("Errand skip available in {}", MinSecText(static_cast<long>(left))));
					Finish("denied: " + why);
				}
			} else if (n == "granted") {
				std::string req, q;
				double      secs = 0;
				ss >> req >> q >> secs;
				if (g_job.phase == Phase::kWaiting && g_job.req == req) {
					g_remaining = secs;
					g_job.phase = Phase::kWalking;
					g_job.until = Clock::now();
				}
			} else if (n == "reward") {  // another player skipped an errand and the party shares it: ours, once
				std::string req, q;
				int         from = 0;
				double      secs = 0;
				ss >> req >> q >> from >> secs;
				g_remaining = (std::max)(g_remaining, secs);
				if (!g_paid.contains(req)) {
					const auto id = Hex(q);
					for (const auto& e : g_errands) {
						if (e.form == id) {
							PayShare(e);
							++g_rewards;
							const auto who = net::NameOf(static_cast<std::uint16_t>(from));
							Hud(std::format("{} skipped an errand: you share the reward", who.empty() ? "A party member" : who));
							Record(std::format("shared reward for {} from {} [{}]", e.edid, who, RewardText(e)));
						}
					}
					g_paid.insert(req);
					std::ofstream f(kPaidFile, std::ios::app);
					f << req << '\n';
				}
				Send("ack", std::format("{} {}", g_pid, req));
			}
		}
	}

	std::string MinSec(long a_seconds)
	{
		return MinSecText(a_seconds);
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != kNs) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void OnGameLoaded()
	{
		g_seen.clear();
		g_told.clear();
		g_started.clear();
		g_lastStage.clear();
		g_baseline = false;
		g_job = Job{};
	}

	void Update()
	{
		if (!g_loaded) {
			Load();
		}
		if (!g_set.skip || (g_errands.empty() && g_notYet.empty())) {
			return;
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* ui = RE::UI::GetSingleton();
		if (!player || !player->Is3DLoaded() || !ui || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) || ui->IsMenuOpen(RE::MainMenu::MENU_NAME)) {
			return;  // (what the server told us waits until we are in the world)
		}
		const auto now = Clock::now();
		const auto dt = (std::min)(1.0, std::chrono::duration<double>(now - g_last).count());
		g_last = now;
		const bool playing = !ui->GameIsPaused();
		if (playing) {
			g_remaining = (std::max)(0.0, g_remaining - dt);   // (the server's party clock only runs while a game is in the world and unpaused)
			if (net::MyId() != 0 && now - g_lastBeat >= kHeartbeat) {
				g_lastBeat = now;
				Send("tick", g_pid);
			}
		}
		std::deque<sk::net::ModEvent> in;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
		}
		for (const auto& m : in) {
			Handle(m);
		}
		switch (g_job.phase) {
		case Phase::kIdle: {
			if (now < g_next) {
				return;
			}
			g_next = now + std::chrono::seconds(1);
			for (const auto& e : g_errands) {   // a quest whose stage fell back is a new instance: offered anew
				if (auto* q = RE::TESForm::LookupByID<RE::TESQuest>(Local(e.form)); q && q->IsRunning()) {
					const auto stage = q->GetCurrentStageID();
					if (auto it = g_lastStage.find(q->GetFormID()); it != g_lastStage.end() && stage < it->second) {
						g_seen.erase(q->GetFormID());
						g_told.erase(q->GetFormID());
						g_started.erase(q->GetFormID());
					}
					g_lastStage[q->GetFormID()] = stage;
				}
			}
			for (auto it = g_seen.begin(); it != g_seen.end();) {  // an errand that stopped or completed can be offered again next time it starts
				auto* q = RE::TESForm::LookupByID<RE::TESQuest>(*it);
				if (!q || !q->IsRunning() || q->IsCompleted()) {
					g_told.erase(*it);
					g_started.erase(*it);
					it = g_seen.erase(it);
				} else {
					++it;
				}
			}
			for (const auto& [form, why] : g_notYet) {  // said once: this errand can't be skipped yet
				auto* q = RE::TESForm::LookupByID<RE::TESQuest>(Local(form));
				if (q && q->IsRunning() && !q->IsCompleted() && q->GetCurrentStageID() > 0 && g_baseline && !g_told.contains(q->GetFormID())) {
					g_told.insert(q->GetFormID());
					logger::info("errands: '{}' can't be skipped yet ({})", q->GetName(), why);
				}
			}
			for (const auto& e : g_errands) {
				RE::TESQuest* q = nullptr;
				if (!Active(e, q) || g_seen.contains(q->GetFormID())) {
					continue;
				}
				if (!g_baseline) {
					g_seen.insert(q->GetFormID());  // already under way when we first looked: not an offer
					continue;
				}
				if (g_set.offer == "off") {
					g_seen.insert(q->GetFormID());
					continue;
				}
				if (!Calm(player)) {
					continue;  // (offered when things are calm)
				}
				if (!g_started.contains(q->GetFormID())) {
					g_started[q->GetFormID()] = std::time(nullptr);
				}
				g_job.e = &e;
				g_job.quest = q->GetFormID();
				logger::info("errands: '{}' ({}) started at stage {}; cooldown left {} s", q->GetName(), e.edid, q->GetCurrentStageID(), static_cast<long>(g_remaining));
				if (net::MyId() != 0) {
					Send("ask", g_pid);
				}
				g_job.phase = Phase::kAsking;
				g_job.until = now + std::chrono::milliseconds(700);
				return;
			}
			g_baseline = true;
			break;
		}
		case Phase::kAsking: {
			auto* q = RE::TESForm::LookupByID<RE::TESQuest>(g_job.quest);
			if (!q || !q->IsRunning() || q->IsCompleted()) {
				return Finish("the quest ended");
			}
			if (now < g_job.until || !Calm(player)) {
				return;
			}
			if (g_remaining > 0.5) {  // cooling down: no box, a line on the HUD; offered when it ends
				if (!g_told.contains(g_job.quest)) {
					g_told.insert(g_job.quest);
					Hud(std::format("Errand skip available in {}", MinSecText(static_cast<long>(std::ceil(g_remaining)))));
				}
				g_next = now + std::chrono::seconds(5);
				return Finish("cooling down; not offered");
			}
			g_seen.insert(g_job.quest);
			if (g_set.offer == "auto") {
				Request();
			} else {
				ShowBox(*g_job.e, q);
				g_job.phase = Phase::kShowing;
			}
			break;
		}
		case Phase::kShowing: {
			const int c = g_choice.exchange(-1);
			if (c == 1) {
				Request();
			} else if (c == 0) {
				Finish("declined: playing it");
			}
			break;
		}
		case Phase::kWaiting:
			if (now >= g_job.until) {  // no answer: fail closed, nothing is skipped
				Hud("Errand skip: no answer from the server, so not skipped");
				Finish("not skipped: the server didn't answer");
			}
			break;
		case Phase::kWalking:
			Walk();
			break;
		case Phase::kSettling:
			Settle();
			break;
		}
	}

	namespace
	{
		class LogInt : public RE::BSScript::IStackCallbackFunctor
		{
		public:
			explicit LogInt(std::string a_what) :
				_what(std::move(a_what)) {}
			void operator()(RE::BSScript::Variable a_v) override { logger::info("console: errands: {} = {}", _what, a_v.GetSInt()); }
			void SetObject(const RE::BSTSmartPointer<RE::BSScript::Object>&) override {}

		private:
			std::string _what;
		};

		std::map<RE::FormID, float> g_globals;
	}

	// Dev: "!errands" (summary), "!errands stat <name>", "!errands globals" (what changed since the last call), "!errands quest <hex>".
	void Dev(const std::string& a_args)
	{
		std::istringstream in(a_args);
		std::string        what, arg;
		in >> what;
		std::getline(in >> std::ws, arg);
		if (what == "stat") {
			auto* vm = RE::BSScript::Internal::VirtualMachine::GetSingleton();
			Args                                                   args({ [&] { Arg a; a.k = Arg::K::kString; a.s = arg; return a; }() });
			RE::BSTSmartPointer<RE::BSScript::IStackCallbackFunctor> cb = RE::make_smart<LogInt>("stat '" + arg + "'");
			if (vm) {
				vm->DispatchStaticCall("Game", "QueryStat", &args, cb);
			}
		} else if (what == "globals") {
			std::string out;
			int         n = 0;
			for (auto* g : RE::TESDataHandler::GetSingleton()->GetFormArray<RE::TESGlobal>()) {
				if (!g) {
					continue;
				}
				const auto it = g_globals.find(g->GetFormID());
				if (it != g_globals.end() && it->second != g->value && n++ < 40) {
					out += std::format(" {:08X} {} ({}) {}->{};", g->GetFormID(), g->GetFormEditorID(), "", it->second, g->value);
				}
				g_globals[g->GetFormID()] = g->value;
			}
			logger::info("console: errands: globals changed:{}", out.empty() ? " none" : out);
		} else if (what == "quest") {
			auto* q = RE::TESForm::LookupByID<RE::TESQuest>(Hex(arg));
			logger::info("console: errands: quest {} '{}': {}, {}, stage {}", arg, q ? q->GetName() : "?", q && q->IsRunning() ? "running" : "not running",
				q && q->IsCompleted() ? "completed" : "not completed", q ? q->GetCurrentStageID() : 0);
		} else {
			logger::info("console: {}", Summary());
		}
	}

	std::string Summary()
	{
		return std::format("errands: skip {}, offer {}, reward {}, cooldown x{:.2f}; {} skippable errands, {} not yet; {} offers, {} skips, {} shared rewards; party cooldown left {} s; id {}",
			g_set.skip, g_set.offer, g_set.reward, g_set.cooldown, g_errands.size(), g_notYet.size(), g_offers, g_skips, g_rewards, static_cast<long>(g_remaining), g_pid);
	}
}
