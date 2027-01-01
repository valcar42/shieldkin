#include "Loadouts.h"

#include "Avatars.h"
#include "Coop.h"
#include "Gates.h"
#include "LoadoutRules.h"
#include "LoadoutWheel.h"
#include "LoadoutWheelView.h"
#include "Net.h"
#include "NewRun.h"
#include "Quests.h"
#include "Tune.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <deque>
#include <map>
#include <mutex>
#include <set>
#include <sstream>

namespace shieldkin::loadouts
{
	namespace
	{
		constexpr const char* kNs = "shieldkin.loadout";
		constexpr const char* kIni = "Data/SKSE/Plugins/ShieldKin.ini";
		constexpr int           kMax = 8;
		constexpr float         kCmPerUnit = 1.4286f;  // a game unit in centimetres
		constexpr std::uint32_t kGrip = 2, kTrigger = 33;  // OpenVR button ids (as Gestures.cpp)

		namespace lr = loadout_rules;

		using Clock = std::chrono::steady_clock;

		struct Loadout
		{
			bool                    set{ false };
			bool                    stealth{ false };
			bool                    synced{ false };  // the server accepted it
			std::string             name;
			RE::FormID              right{}, left{}, ammo{}, shout{};
			std::vector<RE::FormID> armour, potions;  // local ids (the co-save and the wire use the server's numbering)
		};

		struct Settings
		{
			int         slots{ 4 };
			bool        handRight{ false };
			bool        stick{ true };
			enum class Face { kWheel, kHud, kBox } face{ Face::kWheel };
			bool        consumeStick{ true };
			bool        suggest{ true };
			float       rekit{ 3.0f };
		};

		// One swap, for the eyes (the gym reads the timings) and the log.
		struct Rec
		{
			std::string req;
			int         slot{};
			bool        combat{};
			double      secs{};
			long long   startMs{}, weaponsMs{}, armourMs{};
			std::string outcome{ "asked" };
		};

		struct Gear
		{
			RE::FormID              right{}, left{}, ammo{}, shout{};
			std::vector<RE::FormID> armour;
			int                     slot{ -1 };
			RE::FormID              dressedBody{};
			double                  checked{};
			bool                    dirty{ true };
		};

		std::mutex                    g_lock;
		std::deque<sk::net::ModEvent> g_inbox;  // from the net thread
		newrun::Owed g_newRun;  // (under g_lock; r1097) what only the game thread touches is dropped where the inbox is taken
		bool                          g_loaded = false;
		Settings                      g_set;
		Loadout                       g_slot[kMax];
		int                           g_active = -1;
		std::vector<Rec>              g_recs;
		int                           g_reqs = 0;
		int                           g_forceCombat = -1;  // fixture: -1 the game's own, 0 / 1 claimed (noted in the scene's summary)
		std::map<std::uint16_t, Gear> g_gear;              // other players' gear, by session id (game thread)

		// the swap in progress
		struct Active
		{
			bool                    on{ false };
			std::string             req;
			int                     slot{ -1 };
			double                  endAt{};   // when the armour goes on
			bool                    exposed{ false };
			std::vector<RE::FormID> old;       // the armour worn when the re-kit began
			double                  startedAt{};
			int                     rec{ -1 };
		};
		Active g_swap;
		double g_hitAt = 0.0;  // when the player was last hit

		// the wheel
		loadout_wheel::Wheel g_wheel;
		bool                 g_trigger[2]{}, g_grip[2]{};  // by hand: 0 left, 1 right
		float                g_stickX = 0, g_stickY = 0;
		struct BotWheel
		{
			int    slot{ -1 };
			double t{};
			bool   stick{ false };
		};
		BotWheel g_bot;
		// FIXTURE (`!loadout define`): the slot's save waits until the inventory shows the gear just added, and a console swap waits for the
		// server's `saved` (gym loadout-swap, every run 10-31 to 11-08: the defines went out in the frame the items were added, the server
		// refused both as not-held, and every swap after was refused as empty: no player ever changed kit).
		constexpr double kDefineWait = 3.0;
		double           g_defineAt[kMax]{};  // when the slot was defined and its save is still to send (0: none)
		struct DeferredSwap
		{
			int         slot{ -1 };
			double      until{};
			std::string source;
		} g_deferredSwap;
		struct StickTest
		{
			bool  on{ false }, haveClosed{ false }, haveOpen{ false };
			float closed[2]{}, open[2]{};
		};
		StickTest g_stickTest;  // a bot's stick pushed through the same consume path ("!loadout wheel n stick")
		long long g_stickConsumed = 0;  // when the wheel last swallowed a stick event (the eyes report it)
		bool     g_needHello = true;  // say hello (and send the saved loadouts) at join, after a reconnect and after a load
		int      g_lastHl = -1;
		bool     g_wheelWasOpen = false;
		std::string g_favNote;  // what the Favorites menu probe saw

		// suggestions and hints waiting on the player's answer
		struct Pending
		{
			std::atomic<int> answer{ -1 };  // the box's answer (game thread): 0 no, 1 yes
			std::atomic<int> button{ -1 };  // which button
			std::vector<int> boxSegs;       // the slots a list box offers, in button order
			int              slot{ -1 };
			std::vector<RE::FormID> armour;
			bool             isHint{ false };
			bool             live{ false };
		};
		Pending g_ask;

		double Now()
		{
			return std::chrono::duration<double>(Clock::now().time_since_epoch()).count();
		}
		long long WallMs()
		{
			return std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::system_clock::now().time_since_epoch()).count();
		}

		RE::PlayerCharacter* P() { return RE::PlayerCharacter::GetSingleton(); }

		std::uint32_t ToNet(RE::FormID a_local)
		{
			if (!a_local) {
				return 0;
			}
			const auto s = quests::ToServer(a_local);
			return s ? s : a_local;
		}
		RE::FormID ToGame(std::uint32_t a_net)
		{
			if (!a_net) {
				return 0;
			}
			const auto l = quests::ToLocal(a_net);
			return l ? l : a_net;
		}

		void Hud(const std::string& a_text) { RE::SendHUDMessage::ShowHUDMessage(a_text.c_str()); }

		std::string Enc(const std::string& a_s)
		{
			std::string o;
			for (unsigned char c : a_s) {
				if (std::isalnum(c) || c == '-' || c == '_' || c == '.') {
					o.push_back(static_cast<char>(c));
				} else {
					o += std::format("%{:02X}", c);
				}
			}
			return o.empty() ? "%" : o;
		}
		std::string Dec(const std::string& a_s)
		{
			if (a_s == "%") {
				return {};
			}
			std::string o;
			for (std::size_t i = 0; i < a_s.size(); ++i) {
				if (a_s[i] == '%' && i + 2 < a_s.size() + 0 && std::isxdigit(static_cast<unsigned char>(a_s[i + 1])) && std::isxdigit(static_cast<unsigned char>(a_s[i + 2]))) {
					o.push_back(static_cast<char>(std::stoi(a_s.substr(i + 1, 2), nullptr, 16)));
					i += 2;
				} else {
					o.push_back(a_s[i]);
				}
			}
			return o;
		}
		std::string JsonEsc(const std::string& a_s)
		{
			std::string o;
			for (char c : a_s) {
				if (c == '"' || c == '\\') {
					o.push_back('\\');
				}
				if (static_cast<unsigned char>(c) >= 0x20) {
					o.push_back(c);
				}
			}
			return o;
		}

		std::string One(RE::FormID a_f) { return a_f ? std::format("{:08X}", ToNet(a_f)) : "-"; }
		std::string Csv(const std::vector<RE::FormID>& a_v)
		{
			std::string o;
			for (auto f : a_v) {
				o += (o.empty() ? "" : ",") + std::format("{:08X}", ToNet(f));
			}
			return o.empty() ? "-" : o;
		}
		std::vector<RE::FormID> ParseCsv(const std::string& a_s)
		{
			std::vector<RE::FormID> v;
			if (a_s == "-") {
				return v;
			}
			std::istringstream ss(a_s);
			for (std::string t; std::getline(ss, t, ',');) {
				if (auto f = ToGame(static_cast<std::uint32_t>(std::strtoul(t.c_str(), nullptr, 16)))) {
					v.push_back(f);
				}
			}
			return v;
		}
		RE::FormID ParseOne(const std::string& a_s) { return a_s == "-" ? 0 : ToGame(static_cast<std::uint32_t>(std::strtoul(a_s.c_str(), nullptr, 16))); }

		void Send(const char* a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		void Load()
		{
			g_loaded = true;
			g_set.slots = std::clamp(static_cast<int>(GetPrivateProfileIntA("Loadouts", "Slots", 4, kIni)), 1, kMax);
			char buf[64];
			GetPrivateProfileStringA("Loadouts", "WheelHand", "left", buf, sizeof buf, kIni);
			g_set.handRight = std::string(buf) == "right";
			g_set.stick = GetPrivateProfileIntA("Loadouts", "WheelStick", 1, kIni) != 0;
			GetPrivateProfileStringA("Loadouts", "Face", "wheel", buf, sizeof buf, kIni);
			g_set.face = std::string(buf) == "hud" ? Settings::Face::kHud : std::string(buf) == "box" ? Settings::Face::kBox : Settings::Face::kWheel;
			g_set.consumeStick = GetPrivateProfileIntA("Loadouts", "StickConsume", 1, kIni) != 0;
			g_set.suggest = GetPrivateProfileIntA("Loadouts", "Suggest", 1, kIni) != 0;
			GetPrivateProfileStringA("Loadouts", "Rekit", "3.0", buf, sizeof buf, kIni);
			g_set.rekit = (std::max)(0.0f, static_cast<float>(std::atof(buf)));
			g_wheel.stick = g_set.stick;
			logger::info("loadouts: on; {} slots, wheel at the {} wrist, stick {}, face {}, suggest {}", g_set.slots, g_set.handRight ? "right" : "left", g_set.stick, g_set.face == Settings::Face::kBox ? "box" : g_set.face == Settings::Face::kHud ? "hud" : "wheel", g_set.suggest);
		}

		// ---- reading the player's gear -------------------------------------------------------------------------------

		bool IsShield(const RE::TESObjectARMO* a) { return a->GetSlotMask().any(RE::BGSBipedObjectForm::BipedObjectSlot::kShield); }

		std::vector<RE::TESObjectARMO*> WornArmour(RE::Actor* a_actor)
		{
			std::vector<RE::TESObjectARMO*> v;
			if (!a_actor) {
				return v;
			}
			for (auto& [obj, entry] : a_actor->GetInventory([](RE::TESBoundObject& o) { return o.IsArmor(); })) {
				auto* armo = obj ? obj->As<RE::TESObjectARMO>() : nullptr;
				if (armo && entry.second && entry.second->IsWorn() && !IsShield(armo)) {
					v.push_back(armo);
				}
			}
			return v;
		}

		RE::TESAmmo* WornAmmo(RE::Actor* a_actor)
		{
			for (auto& [obj, entry] : a_actor->GetInventory([](RE::TESBoundObject& o) { return o.IsAmmo(); })) {
				if (entry.second && entry.second->IsWorn()) {
					return obj->As<RE::TESAmmo>();
				}
			}
			return nullptr;
		}

		lr::Weapon WeaponKind(RE::FormID a_id)
		{
			auto* f = a_id ? RE::TESForm::LookupByID(a_id) : nullptr;
			if (!f) {
				return lr::Weapon::kNone;
			}
			if (f->As<RE::SpellItem>()) {
				return lr::Weapon::kSpell;
			}
			if (auto* a = f->As<RE::TESObjectARMO>()) {
				return IsShield(a) ? lr::Weapon::kShield : lr::Weapon::kNone;
			}
			if (auto* w = f->As<RE::TESObjectWEAP>()) {
				switch (w->GetWeaponType()) {
				case RE::WEAPON_TYPE::kOneHandSword: return lr::Weapon::kSword;
				case RE::WEAPON_TYPE::kOneHandDagger: return lr::Weapon::kDagger;
				case RE::WEAPON_TYPE::kOneHandAxe: return lr::Weapon::kAxe;
				case RE::WEAPON_TYPE::kOneHandMace: return lr::Weapon::kMace;
				case RE::WEAPON_TYPE::kTwoHandSword: return lr::Weapon::kGreatsword;
				case RE::WEAPON_TYPE::kTwoHandAxe: return lr::Weapon::kBattleaxe;
				case RE::WEAPON_TYPE::kBow: return lr::Weapon::kBow;
				case RE::WEAPON_TYPE::kCrossbow: return lr::Weapon::kCrossbow;
				case RE::WEAPON_TYPE::kStaff: return lr::Weapon::kStaff;
				default: return lr::Weapon::kNone;
				}
			}
			return lr::Weapon::kNone;
		}

		lr::Style StyleOfLoadout(const Loadout& l) { return lr::StyleOf(WeaponKind(l.right), WeaponKind(l.left), l.stealth); }

		std::string NameOf(RE::FormID a_id)
		{
			auto* f = a_id ? RE::TESForm::LookupByID(a_id) : nullptr;
			const char* n = f ? f->GetName() : nullptr;
			return n && *n ? n : "";
		}

		// the main weapon's name, for a segment
		std::string MainText(const Loadout& l)
		{
			for (auto f : { l.right, l.left }) {
				if (const auto n = NameOf(f); !n.empty() && WeaponKind(f) != lr::Weapon::kShield) {
					return n;
				}
			}
			return "empty hands";
		}

		// ---- applying -----------------------------------------------------------------------------------------------------

		RE::BGSEquipSlot* HandSlot(bool a_left) { return RE::TESForm::LookupByID<RE::BGSEquipSlot>(a_left ? 0x13F43 : 0x13F42); }

		void EquipHand(RE::Actor* a, RE::FormID a_id, bool a_left, bool a_addIfMissing)
		{
			auto* mgr = RE::ActorEquipManager::GetSingleton();
			auto* cur = a->GetEquippedObject(a_left);
			if (a_id == 0) {
				if (cur && cur->As<RE::TESBoundObject>()) {
					mgr->UnequipObject(a, cur->As<RE::TESBoundObject>(), nullptr, 1, HandSlot(a_left), false, true, true, false);
				}
				return;
			}
			if (cur && cur->GetFormID() == a_id) {
				return;
			}
			if (auto* sp = RE::TESForm::LookupByID<RE::SpellItem>(a_id)) {
				if (a_addIfMissing && !a->HasSpell(sp)) {
					a->AddSpell(sp);
				}
				mgr->EquipSpell(a, sp, HandSlot(a_left));
				return;
			}
			auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(a_id);
			if (!obj) {
				return;
			}
			if (a_addIfMissing && a->GetInventoryCounts([&](RE::TESBoundObject& o) { return &o == obj; }).empty()) {
				a->AddObjectToContainer(obj, nullptr, 1, nullptr);
			}
			auto* w = obj->As<RE::TESObjectWEAP>();
			const bool two = w && (w->IsTwoHandedSword() || w->IsTwoHandedAxe() || w->IsBow() || w->IsCrossbow());
			mgr->EquipObject(a, obj, nullptr, 1, (w && !two) ? HandSlot(a_left) : nullptr, false, true, true, false);
		}

		void ApplyHands(RE::Actor* a, RE::FormID a_r, RE::FormID a_l, RE::FormID a_ammo, RE::FormID a_shout, bool a_addIfMissing)
		{
			EquipHand(a, a_l, true, a_addIfMissing);  // (the left first: a two-handed right-hand item clears it)
			EquipHand(a, a_r, false, a_addIfMissing);
			auto* mgr = RE::ActorEquipManager::GetSingleton();
			if (a_ammo) {
				if (auto* am = RE::TESForm::LookupByID<RE::TESBoundObject>(a_ammo)) {
					if (a_addIfMissing && a->GetInventoryCounts([&](RE::TESBoundObject& o) { return &o == am; }).empty()) {
						a->AddObjectToContainer(am, nullptr, 20, nullptr);
					}
					mgr->EquipObject(a, am, nullptr, 1, nullptr, false, true, false, false);
				}
			}
			if (a_shout) {
				if (auto* sh = RE::TESForm::LookupByID<RE::TESShout>(a_shout)) {
					mgr->EquipShout(a, sh);
				}
			}
		}

		// Puts exactly this armour on: everything else worn (shield excepted) comes off. `a_addIfMissing` is for avatars, which own nothing.
		void ApplyArmour(RE::Actor* a, const std::vector<RE::FormID>& a_set, bool a_addIfMissing)
		{
			auto* mgr = RE::ActorEquipManager::GetSingleton();
			const std::set<RE::FormID> want(a_set.begin(), a_set.end());
			for (auto* worn : WornArmour(a)) {
				if (!want.count(worn->GetFormID())) {
					mgr->UnequipObject(a, worn, nullptr, 1, nullptr, false, true, false, false);
				}
			}
			const auto now = WornArmour(a);
			for (auto f : a_set) {
				auto* armo = RE::TESForm::LookupByID<RE::TESObjectARMO>(f);
				if (!armo || std::any_of(now.begin(), now.end(), [&](auto* w) { return w == armo; })) {
					continue;
				}
				if (a_addIfMissing && a->GetInventoryCounts([&](RE::TESBoundObject& o) { return &o == armo; }).empty()) {
					a->AddObjectToContainer(armo, nullptr, 1, nullptr);
				}
				mgr->EquipObject(a, armo, nullptr, 1, nullptr, false, true, false, false);
			}
		}

		std::set<RE::FormID> WornSet(RE::Actor* a)
		{
			std::set<RE::FormID> s;
			for (auto* w : WornArmour(a)) {
				s.insert(w->GetFormID());
			}
			return s;
		}

		bool SameArmour(RE::Actor* a, const std::vector<RE::FormID>& a_set)
		{
			return WornSet(a) == std::set<RE::FormID>(a_set.begin(), a_set.end());
		}

		// ---- capturing and counting --------------------------------------------------------------------------------------

		Loadout Capture(RE::PlayerCharacter* p, const std::string& a_name, bool a_stealth)
		{
			Loadout l;
			l.set = true;
			l.stealth = a_stealth;
			auto id = [](RE::TESForm* f) { return f ? f->GetFormID() : 0u; };
			l.right = id(p->GetEquippedObject(false));
			l.left = id(p->GetEquippedObject(true));
			if (WeaponKind(l.right) != lr::Weapon::kNone && (WeaponKind(l.right) == lr::Weapon::kGreatsword || WeaponKind(l.right) == lr::Weapon::kBattleaxe)) {
				l.left = 0;
			}
			l.ammo = id(WornAmmo(p));
			if (auto* power = p->GetActorRuntimeData().selectedPower; power && power->As<RE::TESShout>()) {
				l.shout = power->GetFormID();
			}
			for (auto* w : WornArmour(p)) {
				l.armour.push_back(w->GetFormID());
			}
			std::sort(l.armour.begin(), l.armour.end());
			l.name = a_name;
			return l;
		}

		// "form:count" words for everything a loadout needs. Spells and shouts are declared 255 (known, not carried).
		std::string HeldWords(RE::PlayerCharacter* p, const Loadout& l)
		{
			std::set<RE::FormID> forms;
			for (auto f : { l.right, l.left, l.ammo, l.shout }) {
				if (f) forms.insert(f);
			}
			forms.insert(l.armour.begin(), l.armour.end());
			forms.insert(l.potions.begin(), l.potions.end());
			std::string o;
			if (forms.empty()) {
				return "-";
			}
			auto inv = p->GetInventoryCounts();
			for (auto f : forms) {
				int n = 0;
				auto* form = RE::TESForm::LookupByID(f);
				if (form && (form->As<RE::SpellItem>() || form->As<RE::TESShout>())) {
					n = 255;
				} else if (auto* bound = form ? form->As<RE::TESBoundObject>() : nullptr) {
					if (auto it = inv.find(bound); it != inv.end()) {
						n = (std::max)(0, it->second);
					}
				}
				o += std::format("{}{:08X}:{}", o.empty() ? "" : ",", ToNet(f), n);
			}
			return o;
		}

		std::string NextReq() { return std::format("lo-{}-{:x}", coop::Pid().substr(0, 6), ++g_reqs + static_cast<int>(std::time(nullptr) & 0xFFFFF)); }

		void SendSave(int a_slot)
		{
			auto* p = P();
			if (!p || net::MyId() == 0 || !g_slot[a_slot].set) {
				return;
			}
			const auto& l = g_slot[a_slot];
			Send("save", std::format("{} {} {} {} {} {} {} {} {} {} {}", coop::Pid(), NextReq(), a_slot, Enc(l.name), One(l.right), One(l.left), One(l.ammo), One(l.shout), Csv(l.armour), Csv(l.potions), HeldWords(p, l)));
		}

		// ---- the swap ---------------------------------------------------------------------------------------------------

		bool InCombat(RE::PlayerCharacter* p)
		{
			if (g_forceCombat >= 0) {
				return g_forceCombat != 0;
			}
			return p->IsInCombat();
		}

		void Finish(const char* a_outcome)
		{
			if (g_swap.rec >= 0 && g_swap.rec < static_cast<int>(g_recs.size())) {
				g_recs[g_swap.rec].outcome = a_outcome;
			}
			g_swap = Active{};
		}

		void Begin(int a_slot, double a_secs, const std::string& a_req)
		{
			auto* p = P();
			if (!p || a_slot < 0 || a_slot >= kMax || !g_slot[a_slot].set) {
				return;
			}
			const auto& l = g_slot[a_slot];
			g_swap = Active{};
			g_swap.on = true, g_swap.req = a_req, g_swap.slot = a_slot, g_swap.startedAt = Now();
			for (std::size_t i = g_recs.size(); i-- > 0;) {
				if (g_recs[i].req == a_req) {
					g_swap.rec = static_cast<int>(i);
					g_recs[i].secs = a_secs;
					break;
				}
			}
			ApplyHands(p, l.right, l.left, l.ammo, l.shout, false);  // weapons at once
			g_active = a_slot;
			if (g_swap.rec >= 0) {
				g_recs[g_swap.rec].weaponsMs = WallMs();
			}
			if (net::MyId() != 0) {
				Send("applied", std::format("{} {} w", coop::Pid(), a_req));
			}
			const bool differs = !SameArmour(p, l.armour);
			if (a_secs > 0.01) {
				if (differs) {  // exposed for the whole re-kit
					for (auto* w : WornArmour(p)) {
						g_swap.old.push_back(w->GetFormID());
					}
					ApplyArmour(p, {}, false);
					g_swap.exposed = true;
				}
				g_swap.endAt = Now() + a_secs;
				Hud(std::format("Re-kitting for {}... {:.0f} s, a hit interrupts it", l.name, a_secs));
			} else {
				if (differs) {
					ApplyArmour(p, l.armour, false);
				}
				g_swap.endAt = 0;
				if (net::MyId() != 0) {
					Send("applied", std::format("{} {} a", coop::Pid(), a_req));
				}
				if (g_swap.rec >= 0) {
					g_recs[g_swap.rec].armourMs = WallMs();
				}
				Hud(std::format("Loadout: {} ({})", l.name, MainText(l)));
				Finish("done");
			}
			logger::info("loadouts: swap {} -> '{}' ({}) rekit {:.1f}s{}", a_req, l.name, MainText(l), a_secs, differs ? "" : ", armour already matches");
		}

		void TickSwap()
		{
			auto* p = P();
			if (!g_swap.on || !p || g_swap.endAt <= 0.0) {
				return;
			}
			const auto  now = Now();
			const auto& l = g_slot[g_swap.slot];
			if (g_hitAt > g_swap.startedAt) {  // interrupted: a hit landed on the player after the re-kit began
				if (g_swap.exposed) {
					ApplyArmour(p, g_swap.old, false);
				}
				if (net::MyId() != 0) {
					Send("applied", std::format("{} {} x", coop::Pid(), g_swap.req));
				}
				Hud("Re-kit interrupted: the old armour is back on");
				Finish("interrupted");
				return;
			}
			if (now >= g_swap.endAt) {
				if (g_swap.exposed) {
					ApplyArmour(p, l.armour, false);
				}
				if (net::MyId() != 0) {
					Send("applied", std::format("{} {} a", coop::Pid(), g_swap.req));
				}
				if (g_swap.rec >= 0) {
					g_recs[g_swap.rec].armourMs = WallMs();
				}
				Hud(std::format("Loadout: {} ({})", l.name, MainText(l)));
				Finish("done");
			}
		}

		// The one action a confirmed wheel segment, a bot's "swap" and a hint's "yes" all run.
		void RequestSwap(int a_slot, const char* a_source)
		{
			auto* p = P();
			if (!p || a_slot < 0 || a_slot >= kMax || !g_slot[a_slot].set) {
				Hud("No loadout there");
				return;
			}
			if (g_swap.on) {
				Hud("Still changing kit");
				return;
			}
			const bool combat = InCombat(p);
			Rec r;
			r.req = NextReq();
			r.slot = a_slot;
			r.combat = combat;
			r.startMs = WallMs();
			g_recs.push_back(r);
			if (g_recs.size() > 40) {
				g_recs.erase(g_recs.begin());
			}
			logger::info("loadouts: swap to slot {} asked by {} (combat {})", a_slot, a_source, combat);
			if (net::MyId() == 0) {  // no server: the same rule, locally (instant out of combat, the timed re-kit in combat)
				Begin(a_slot, combat ? g_set.rekit : 0.0, r.req);
				return;
			}
			Send("swap", std::format("{} {} {} {} {}", coop::Pid(), g_recs.back().req, a_slot, combat ? 1 : 0, HeldWords(p, g_slot[a_slot])));
		}

		// Every item the loadout needs is in the pack (spells and shouts count as known).
		bool HeldAll(RE::PlayerCharacter* a_p, const Loadout& a_l)
		{
			const auto w = HeldWords(a_p, a_l);
			if (w == "-") {
				return true;
			}
			std::istringstream ws(w);
			for (std::string t; std::getline(ws, t, ',');) {
				const auto c = t.rfind(':');
				if (c == std::string::npos || std::atoi(t.c_str() + c + 1) <= 0) {
					return false;
				}
			}
			return true;
		}

		// (FIXTURE) a defined slot's save: sent once the pack shows its gear, or after kDefineWait (logged with what it held); then a swap that
		// waited for it.
		void DefinesDue()
		{
			auto* p = P();
			if (!p || net::MyId() == 0) {
				return;
			}
			const double now = Now();
			for (int s = 0; s < kMax; ++s) {
				if (g_defineAt[s] <= 0.0) {
					continue;
				}
				if (!g_slot[s].set) {
					g_defineAt[s] = 0.0;
					continue;
				}
				const bool all = HeldAll(p, g_slot[s]);
				if (all || now - g_defineAt[s] > kDefineWait) {
					logger::info("loadouts: defined slot {}: save sent after {:.2f} s ({}; held {})", s, now - g_defineAt[s], all ? "the pack shows its gear" : "waited out",
						HeldWords(p, g_slot[s]));
					g_defineAt[s] = 0.0;
					SendSave(s);
				}
			}
			auto& d = g_deferredSwap;
			if (d.slot >= 0 && d.slot < kMax && g_defineAt[d.slot] <= 0.0 && (g_slot[d.slot].synced || now > d.until)) {
				const int         slot = d.slot;
				const std::string src = d.source;
				d = DeferredSwap{};
				logger::info("loadouts: the waiting swap to slot {} goes ({})", slot, g_slot[slot].synced ? "saved" : "no answer in time");
				RequestSwap(slot, src.c_str());
			}
		}

		// ---- suggestions -------------------------------------------------------------------------------------------------

		lr::Perks PerksOwned(RE::PlayerCharacter* p)
		{
			lr::Perks out;
			auto* dh = RE::TESDataHandler::GetSingleton();
			if (!dh) {
				return out;
			}
			for (auto* perk : dh->GetFormArray<RE::BGSPerk>()) {
				if (!perk || !perk->GetName() || !p->HasPerk(perk)) {
					continue;
				}
				const std::string n = perk->GetName();
				if (n == "Juggernaut") out.heavyRank += 1;
				else if (n == "Agile Defender") out.lightRank += 1;
				else if (n == "Well Fitted" || n == "Custom Fit") out.fullSetBonus = 0.25f;
				else if (n == "Matching Set") out.matchingSetBonus = 0.25f;
			}
			return out;
		}

		bool HasPerkNamed(RE::PlayerCharacter* p, const std::string& a_name)
		{
			auto* dh = RE::TESDataHandler::GetSingleton();
			if (!dh) {
				return false;
			}
			for (auto* perk : dh->GetFormArray<RE::BGSPerk>()) {
				if (perk && perk->GetName() && a_name == perk->GetName() && p->HasPerk(perk)) {
					return true;
				}
			}
			return false;
		}

		std::uint32_t TagsOf(RE::TESObjectARMO* a)
		{
			std::uint32_t t = 0;
			auto* ench = a->formEnchanting;
			if (!ench) {
				return t;
			}
			for (auto* ef : ench->effects) {
				if (!ef || !ef->baseEffect) {
					continue;
				}
				switch (ef->baseEffect->data.primaryAV) {
				case RE::ActorValue::kMagicka:
				case RE::ActorValue::kMagickaRate:
				case RE::ActorValue::kMagickaRateMult: t |= lr::kTagMagicka; break;
				case RE::ActorValue::kDestruction:
				case RE::ActorValue::kDestructionModifier:
				case RE::ActorValue::kDestructionPowerModifier: t |= lr::kTagSchoolCost; break;
				case RE::ActorValue::kOneHanded:
				case RE::ActorValue::kOneHandedModifier:
				case RE::ActorValue::kOneHandedPowerModifier: t |= lr::kTagOneHanded; break;
				case RE::ActorValue::kTwoHanded:
				case RE::ActorValue::kTwoHandedModifier:
				case RE::ActorValue::kTwoHandedPowerModifier: t |= lr::kTagTwoHanded; break;
				case RE::ActorValue::kArchery:
				case RE::ActorValue::kMarksmanModifier:
				case RE::ActorValue::kMarksmanPowerModifier: t |= lr::kTagMarksman; break;
				case RE::ActorValue::kBlock: t |= lr::kTagBlock; break;
				case RE::ActorValue::kSneak: t |= lr::kTagSneak; break;
				case RE::ActorValue::kStamina:
				case RE::ActorValue::kStaminaRate:
				case RE::ActorValue::kStaminaRateMult: t |= lr::kTagStamina; break;
				case RE::ActorValue::kHealth:
				case RE::ActorValue::kHealRate:
				case RE::ActorValue::kHealRateMult: t |= lr::kTagResist; break;
				default: break;
				}
			}
			return t;
		}

		std::vector<lr::Piece> OwnedPieces(RE::PlayerCharacter* p)
		{
			std::vector<lr::Piece> v;
			using Slot = RE::BGSBipedObjectForm::BipedObjectSlot;
			for (auto& [obj, entry] : p->GetInventory([](RE::TESBoundObject& o) { return o.IsArmor(); })) {
				auto* a = obj ? obj->As<RE::TESObjectARMO>() : nullptr;
				if (!a || entry.first <= 0 || IsShield(a)) {
					continue;
				}
				lr::Piece pc;
				pc.form = a->GetFormID();
				const auto mask = a->GetSlotMask();
				if (mask.any(Slot::kBody)) pc.slot = lr::kBody;
				else if (mask.any(Slot::kHead)) pc.slot = lr::kHead;
				else if (mask.any(Slot::kHands)) pc.slot = lr::kHands;
				else if (mask.any(Slot::kFeet)) pc.slot = lr::kFeet;
				else if (mask.any(Slot::kAmulet) || mask.any(Slot::kRing) || mask.any(Slot::kCirclet)) pc.slot = lr::kJewel;
				else continue;
				pc.kind = a->IsHeavyArmor() ? lr::Kind::kHeavy : a->IsLightArmor() ? lr::Kind::kLight : lr::Kind::kCloth;
				pc.rating = a->GetArmorRating();
				pc.weight = a->weight;
				pc.tags = TagsOf(a);
				// a matching set shares its armor addon family: approximated by the name's first word ("Iron", "Steel", "Leather")
				if (const auto nm = std::string(a->GetName() ? a->GetName() : ""); !nm.empty()) {
					pc.set = static_cast<std::uint32_t>(std::hash<std::string>{}(nm.substr(0, nm.find(' '))) & 0x7FFFFFFF) | 1u;
				}
				v.push_back(pc);
			}
			return v;
		}

		class Answer : public RE::IMessageBoxCallback
		{
		public:
			void Run(std::uint8_t a_button) override
			{
				g_ask.button = a_button;
				g_ask.answer = a_button == 0 ? 1 : 0;
			}
		};

		void AskBox(const std::string& a_body, const std::string& a_yes, const std::string& a_no)
		{
			auto* box = RE::UIMessageDataFactory::Create<RE::MessageBoxData>();
			if (!box) {
				return;
			}
			box->bodyText = a_body.c_str();
			box->buttonText.push_back(a_yes.c_str());
			box->buttonText.push_back(a_no.c_str());
			box->callback = RE::make_smart<Answer>();
			box->isCancellable = true;
			box->verticalButtons = true;
			g_ask.answer = -1;
			g_ask.live = true;
			RE::MessageBoxMenu::QueueMessage(box);
		}

		// Offer the best armour from what the player owns for this loadout's weapons. A suggestion the player confirms, never applied on its own.
		void Suggest(int a_slot, bool a_force)
		{
			auto* p = P();
			if (!p || a_slot < 0 || !g_slot[a_slot].set || g_ask.live) {
				return;
			}
			const auto& l = g_slot[a_slot];
			const auto  style = StyleOfLoadout(l);
			const auto  perks = PerksOwned(p);
			const auto  s = lr::Suggest(OwnedPieces(p), l.armour, style, perks);
			if (!s.worthIt) {
				if (a_force) {
					Hud(std::format("Your armour already suits {}", lr::Name(style)));
				}
				return;
			}
			std::string body = std::format("A better fit for {} ({}):\n", l.name, lr::Name(style));
			for (const auto& r : s.reasons) {
				body += "- " + r.text + "\n";
			}
			for (auto f : s.armour) {
				body += NameOf(f) + ", ";
			}
			body += "\nPerks that help: ";
			const auto kind = s.better.reduction > 0 && !s.armour.empty() ? (RE::TESForm::LookupByID<RE::TESObjectARMO>(s.armour.front()) && RE::TESForm::LookupByID<RE::TESObjectARMO>(s.armour.front())->IsHeavyArmor() ? lr::Kind::kHeavy : lr::Kind::kLight) : lr::Kind::kCloth;
			for (const auto& n : lr::PerksFor(style, kind)) {
				body += n + (HasPerkNamed(p, n) ? " (have)" : " (not yet)") + ", ";
			}
			g_ask.slot = a_slot, g_ask.armour = s.armour, g_ask.isHint = false;
			AskBox(body, "Wear it", "Keep mine");
			logger::info("loadouts: suggestion for slot {}: {} -> {} pieces; {} -> {} percent", a_slot, lr::Name(style), s.armour.size(), s.now.reduction, s.better.reduction);
		}

		void Hint(const std::string& a_tags)
		{
			auto* p = P();
			if (!p || g_ask.live) {
				return;
			}
			const auto h = lr::CounterHint(a_tags);
			std::vector<lr::Style> styles;
			std::vector<int>       idx;
			for (int i = 0; i < kMax; ++i) {
				if (g_slot[i].set) {
					styles.push_back(StyleOfLoadout(g_slot[i]));
					idx.push_back(i);
				}
			}
			int inUse = -1;
			for (std::size_t k = 0; k < idx.size(); ++k) {
				if (idx[k] == g_active) inUse = static_cast<int>(k);
			}
			const int pick = lr::PickLoadout(h, styles, inUse);
			if (h.text.empty() || pick < 0) {
				if (!h.text.empty()) Hud(h.text);
				return;
			}
			g_ask.slot = idx[pick], g_ask.isHint = true, g_ask.armour.clear();
			AskBox(std::format("{}\n\nSwap to {}?", h.text, g_slot[idx[pick]].name), "Swap", "Not now");
			logger::info("loadouts: counter hint '{}' -> slot {}", a_tags, idx[pick]);
		}

		void Saved(int a_slot, bool a_weaponsChanged)
		{
			SendSave(a_slot);
			if (a_weaponsChanged && g_set.suggest) {
				Suggest(a_slot, false);
			}
		}

		// ---- the wheel ---------------------------------------------------------------------------------------------------

		std::vector<int> Segments()
		{
			std::vector<int> v;
			for (int i = 0; i < g_set.slots && i < kMax; ++i) {
				if (g_slot[i].set) v.push_back(i);
			}
			return v;
		}

		RE::NiPoint3 Column(const RE::NiMatrix3& m, int c) { return { m.entry[0][c], m.entry[1][c], m.entry[2][c] }; }

		RE::NiPoint3 Unit(const RE::NiPoint3& v)
		{
			const float l = v.Length();
			return l > 1e-4f ? v / l : v;
		}
		RE::NiPoint3 Cross(const RE::NiPoint3& a, const RE::NiPoint3& b) { return { a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x }; }

		void ShowList(const std::vector<int>& a_segs)
		{
			std::string s = "Loadouts: ";
			for (std::size_t k = 0; k < a_segs.size(); ++k) {
				s += std::format("{}{} {}", k ? "   " : "", k + 1, g_slot[a_segs[k]].name);
			}
			Hud(s);
		}

		void ShowBox(const std::vector<int>& a_segs)
		{
			g_ask.slot = -1, g_ask.isHint = false, g_ask.armour.clear();
			auto* box = RE::UIMessageDataFactory::Create<RE::MessageBoxData>();
			if (!box || g_ask.live) {
				return;
			}
			static std::deque<std::string> keep;  // (the box holds the texts by pointer until it is shown)
			box->bodyText = "Loadouts";
			for (auto i : a_segs) {
				keep.push_back(std::format("{}: {}", g_slot[i].name, MainText(g_slot[i])));
				box->buttonText.push_back(keep.back().c_str());
			}
			while (keep.size() > 64) keep.pop_front();
			box->buttonText.push_back("Cancel");
			g_ask.boxSegs = a_segs;
			box->callback = RE::make_smart<Answer>();
			box->isCancellable = true;
			box->verticalButtons = true;
			g_ask.answer = -1;
			g_ask.live = true;
			g_ask.isHint = false;
			g_ask.slot = -2;  // (a list: the answer is the button number)
			RE::MessageBoxMenu::QueueMessage(box);
		}


		// ---- drawing the wheel (Scaleform on the HUD movie; no image assets: LoadoutWheelView.h says why) ------------------------------

		namespace wv = loadout_wheel;

		// The stick the wheel swallows: while it is open the selecting stick reads as centred to the game, so it does not walk or turn the player.
		bool ConsumeStick(float& a_x, float& a_y)
		{
			if (g_set.consumeStick && g_set.stick && g_wheel.phase() == wv::Phase::kOpen) {
				a_x = 0.0f, a_y = 0.0f;
				g_stickConsumed = WallMs();
				return true;
			}
			return false;
		}

		struct DrawState
		{
			void*                   view{ nullptr };  // the HUD movie the clip lives in (a new movie after a load screen: the clip is made again)
			RE::GFxValue            clip;
			std::vector<RE::GFxValue> labels;
			RE::GFxValue            centre;
			int                     count{ 0 };
			int                     hl{ -2 };
			bool                    open{ false };
			bool                    failed{ false };
			int                     wedges{ 0 };      // polygons drawn at the last redraw
			std::string             centreText;
			long long               shownMs{};
			float                   cx{}, cy{};
			std::string             error;
		};
		DrawState g_draw;

		RE::GFxValue Num(double d)
		{
			RE::GFxValue v;
			v.SetNumber(d);
			return v;
		}
		RE::GFxValue Str(const std::string& s)
		{
			RE::GFxValue v;
			v.SetString(s);
			return v;
		}
		RE::GFxValue Bool(bool b)
		{
			RE::GFxValue v;
			v.SetBoolean(b);
			return v;
		}
		bool Call(RE::GFxValue& a_obj, const char* a_fn, std::initializer_list<RE::GFxValue> a_args, RE::GFxValue* a_ret = nullptr)
		{
			std::vector<RE::GFxValue> args(a_args);
			return a_obj.Invoke(a_fn, a_ret, args.data(), args.size());
		}

		bool Call(RE::GFxValue& a_obj, const char* a_fn)
		{
			return a_obj.Invoke(a_fn, nullptr, nullptr, 0);
		}

		RE::GPtr<RE::GFxMovieView> HudMovie()
		{
			auto* ui = RE::UI::GetSingleton();
			auto  menu = ui ? ui->GetMenu(RE::HUDMenu::MENU_NAME) : RE::GPtr<RE::IMenu>{};
			return menu ? menu->uiMovie : RE::GPtr<RE::GFxMovieView>{};
		}

		void SetText(RE::GFxValue& a_tf, const std::string& a_text, unsigned a_color, bool a_big)
		{
			auto view = HudMovie();
			a_tf.SetMember("text", Str(a_text));
			a_tf.SetMember("textColor", Num(a_color));
			RE::GFxValue fmt;
			if (view) {
				view->CreateObject(&fmt, "TextFormat");
			}
			if (fmt.IsObject()) {
				fmt.SetMember("font", Str("$EverywhereFont"));
				fmt.SetMember("size", Num(a_big ? 22 : 19));
				fmt.SetMember("align", Str("center"));
				fmt.SetMember("bold", Bool(a_big));
				Call(a_tf, "setTextFormat", { fmt });
			}
		}

		// Makes the clip and its text fields when they are missing or belong to an old movie. False if there is no HUD movie to draw on.
		bool DrawEnsure(int a_count, const wv::Look& a_look)
		{
			auto view = HudMovie();
			if (!view) {
				g_draw.error = "no HUD movie";
				return false;
			}
			RE::GFxValue existing;
			const bool   here = view->GetVariable(&existing, "_root.skLoadoutWheel") && existing.IsObject();
			if (here && g_draw.view == view.get() && g_draw.count == a_count && g_draw.labels.size() == static_cast<std::size_t>(a_count)) {
				return true;
			}
			RE::GFxValue root;
			if (!view->GetVariable(&root, "_root") || !root.IsObject()) {
				g_draw.error = "no _root";
				return false;
			}
			g_draw = DrawState{};
			g_draw.view = view.get();
			if (!Call(root, "createEmptyMovieClip", { Str("skLoadoutWheel"), Num(19000) }, &g_draw.clip) || !g_draw.clip.IsObject()) {
				g_draw.error = "createEmptyMovieClip failed";
				return false;
			}
			g_draw.count = a_count;
			for (int i = 0; i < a_count; ++i) {
				const auto   b = wv::LabelBox(i, a_count, a_look);
				RE::GFxValue tf;
				Call(g_draw.clip, "createTextField", { Str(std::format("t{}", i)), Num(100 + i), Num(b.x), Num(b.y), Num(a_look.textW), Num(a_look.textH) }, &tf);
				if (tf.IsObject()) {
					tf.SetMember("selectable", Bool(false));
					tf.SetMember("multiline", Bool(true));
					tf.SetMember("wordWrap", Bool(true));
				}
				g_draw.labels.push_back(tf);
			}
			Call(g_draw.clip, "createTextField", { Str("tc"), Num(200), Num(-a_look.inner + 6), Num(-26), Num(2 * a_look.inner - 12), Num(60) }, &g_draw.centre);
			if (g_draw.centre.IsObject()) {
				g_draw.centre.SetMember("selectable", Bool(false));
				g_draw.centre.SetMember("multiline", Bool(true));
				g_draw.centre.SetMember("wordWrap", Bool(true));
			}
			g_draw.hl = -2;
			return true;
		}

		void Poly(RE::GFxValue& a_clip, const std::vector<wv::Pt>& a_pts, unsigned a_fill, double a_fillAlpha, unsigned a_line, double a_lineAlpha)
		{
			if (a_pts.size() < 3) {
				return;
			}
			Call(a_clip, "lineStyle", { Num(2.0), Num(a_line), Num(a_lineAlpha) });
			Call(a_clip, "beginFill", { Num(a_fill), Num(a_fillAlpha) });
			Call(a_clip, "moveTo", { Num(a_pts[0].x), Num(a_pts[0].y) });
			for (std::size_t k = 1; k < a_pts.size(); ++k) {
				Call(a_clip, "lineTo", { Num(a_pts[k].x), Num(a_pts[k].y) });
			}
			Call(a_clip, "lineTo", { Num(a_pts[0].x), Num(a_pts[0].y) });
			Call(a_clip, "endFill");
		}

		// Shows the wheel at stage position (cx, cy) with segment `a_hl` bright (-1: none). Redraws the polygons only when something changed.
		void DrawShow(const std::vector<int>& a_segs, int a_hl, float a_cx, float a_cy)
		{
			const wv::Look look;
			const int      n = static_cast<int>(a_segs.size());
			if (g_draw.failed || !DrawEnsure(n, look)) {
				g_draw.failed = true;
				return;
			}
			if (g_draw.hl != a_hl) {
				Call(g_draw.clip, "clear");
				wv::Look l2 = look;
				std::vector<wv::Pt> disc;
				for (int d = 0; d < 360; d += 12) {
					disc.push_back({ std::sin(d * 0.0174533f) * (l2.inner - 6), -std::cos(d * 0.0174533f) * (l2.inner - 6) });
				}
				Poly(g_draw.clip, disc, wv::kCentre, 80, wv::kLine, 50);
				int wedges = 0;
				std::vector<std::string> names;
				for (int i = 0; i < n; ++i) {
					const bool hi = i == a_hl;
					Poly(g_draw.clip, wv::Wedge(i, n, look), hi ? wv::kFillHi : wv::kFill, hi ? wv::kFillHiAlpha : wv::kFillAlpha, hi ? wv::kLineHi : wv::kLine, hi ? 100 : 55);
					++wedges;
					const auto& l = g_slot[a_segs[i]];
					names.push_back(l.name);
					SetText(g_draw.labels[i], wv::SegmentText(l.name, MainText(l), look), hi ? wv::kTextHi : wv::kText, hi);
				}
				g_draw.centreText = wv::CentreText(a_hl, names, look);
				SetText(g_draw.centre, g_draw.centreText, wv::kTextHi, a_hl >= 0);
				g_draw.wedges = wedges;
				g_draw.hl = a_hl;
			}
			g_draw.clip.SetMember("_x", Num(a_cx));
			g_draw.clip.SetMember("_y", Num(a_cy));
			g_draw.clip.SetMember("_alpha", Num(100));
			g_draw.clip.SetMember("_visible", Bool(true));
			g_draw.cx = a_cx, g_draw.cy = a_cy;
			g_draw.open = true;
			g_draw.shownMs = WallMs();
		}

		void DrawHide()
		{
			if (g_draw.open && g_draw.clip.IsObject()) {
				g_draw.clip.SetMember("_visible", Bool(false));
			}
			g_draw.open = false;
			g_draw.hl = -2;
		}

		std::string StickTestJson()
		{
			if (!g_stickTest.on) {
				return "null";
			}
			return std::format("{{\"closed\":{},\"open\":{}}}", g_stickTest.haveClosed ? std::format("[{:.2f},{:.2f}]", g_stickTest.closed[0], g_stickTest.closed[1]) : std::string("null"),
				g_stickTest.haveOpen ? std::format("[{:.2f},{:.2f}]", g_stickTest.open[0], g_stickTest.open[1]) : std::string("null"));
		}

		std::string DrawJson()
		{
			return std::format("{{\"face\":\"{}\",\"open\":{},\"clip\":{},\"segments\":{},\"wedges\":{},\"hl\":{},\"centre\":\"{}\",\"x\":{:.0f},\"y\":{:.0f},\"failed\":{},\"error\":\"{}\"}}",
				g_set.face == Settings::Face::kBox ? "box" : g_set.face == Settings::Face::kHud ? "hud" : "wheel", g_draw.open, g_draw.clip.IsObject(), g_draw.count, g_draw.wedges, g_draw.hl < 0 ? -1 : g_draw.hl,
				JsonEsc(g_draw.centreText), g_draw.cx, g_draw.cy, g_draw.failed, JsonEsc(g_draw.error));
		}

		void WheelFrame(float a_dt)
		{
			auto* p = P();
			auto* ui = RE::UI::GetSingleton();
			auto segs = Segments();
			if (!p || !ui || ui->GameIsPaused() || segs.empty()) {
				g_wheel.Reset();
				g_wheelWasOpen = false;
				DrawHide();
				return;
			}
			loadout_wheel::In in;
			in.dt = a_dt;
			in.count = static_cast<int>(segs.size());
			const int offHand = g_set.handRight ? 1 : 0, mainHand = 1 - offHand;
			float stageX = wv::kStageW / 2, stageY = wv::kStageH / 2;  // where the wheel is drawn (a bot's: the middle)
			if (g_bot.slot >= 0) {  // a bot: the same wheel, fed a glance, a fingertip over its segment and then a trigger pull
				g_bot.t += a_dt;
				in.glance.distance = 0.4f, in.glance.viewAngleDeg = 15.0f, in.glance.palmFaceDot = 0.95f, in.glance.palmUpDot = 0.1f;
				const auto seg = std::find(segs.begin(), segs.end(), g_bot.slot);
				if (seg == segs.end()) {
					g_bot = BotWheel{};
					return;
				}
				float x, y;
				loadout_wheel::SegmentCentre(static_cast<int>(seg - segs.begin()), in.count, 9.0f, x, y);
				in.tipValid = true, in.tipX = x, in.tipY = y, in.tipOff = 1.0f;
				in.trigger = g_wheel.phase() == loadout_wheel::Phase::kOpen && g_bot.t > 2.5;  // (open for about two seconds: long enough to be seen and photographed)
				if (g_bot.stick) {  // push a stick through the same consume path a real one takes: closed, then open
					float x = 0.8f, y = -0.5f;
					const bool eaten = ConsumeStick(x, y);
					auto& r = eaten ? g_stickTest.open : g_stickTest.closed;
					(eaten ? g_stickTest.haveOpen : g_stickTest.haveClosed) = true;
					r[0] = x, r[1] = y;
					g_stickTest.on = true;
				}
			} else {
				auto* vr = p->GetVRNodeData();
				auto* hmd = vr ? vr->UprightHmdNode.get() : nullptr;
				auto* wrist = vr ? (offHand ? vr->RightWandNode.get() : vr->LeftWandNode.get()) : nullptr;
				auto* tipNode = vr ? (mainHand ? vr->RightWandNode.get() : vr->LeftWandNode.get()) : nullptr;
				if (!hmd || !wrist || !tipNode) {
					g_wheel.Reset();
					return;
				}
				// palm normal, as Gestures.cpp finds it (the same calibration tunables), and the geometry of the glance
				const int   axis = std::clamp(static_cast<int>(tune::Get("gesture.palmAxis", 0.0f)), 0, 2);
				const float signRight = tune::Get("gesture.palmSign", -1.0f);
				const auto  palm = Unit(Column(wrist->world.rotate, axis) * (offHand ? signRight : -signRight));
				const auto  head = hmd->world.translate;
				const auto  toWrist = wrist->world.translate - head;
				const float dist = toWrist.Length();
				const auto  toFace = dist > 1e-3f ? toWrist / -dist : RE::NiPoint3{};
				const auto  fwd = Unit(Column(hmd->world.rotate, 1));
				in.glance.distance = dist * kCmPerUnit / 100.0f;
				in.glance.viewAngleDeg = dist > 1e-3f ? std::acos(std::clamp(fwd.Dot(toWrist / dist), -1.0f, 1.0f)) * 57.2958f : 180.0f;
				in.glance.palmFaceDot = palm.Dot(toFace);
				in.glance.palmUpDot = palm.z;
				{  // where the wrist is in the view, mapped onto the HUD stage (the wheel is drawn over it)
					const auto  right = Column(hmd->world.rotate, 0), up = Column(hmd->world.rotate, 2);
					const auto  d = dist > 1e-3f ? toWrist / dist : RE::NiPoint3{ 0, 1, 0 };
					const float x = d.Dot(right), y = d.Dot(fwd), z = d.Dot(up);
					const auto  st = wv::ProjectToStage(std::atan2(x, y) * 57.2958f, std::atan2(z, std::sqrt(x * x + y * y)) * 57.2958f, tune::Get("wheel.hudFovH", 70.0f));
					stageX = st.x, stageY = st.y;
				}
				in.glance.trigger = g_trigger[offHand], in.glance.grip = g_grip[offHand];
				// the wheel's plane: over the palm, facing you; up as high as the world's up lies in it
				const auto centre = wrist->world.translate + palm * (6.0f / kCmPerUnit);
				auto       up = RE::NiPoint3{ 0, 0, 1 };
				up = Unit(up - palm * up.Dot(palm));
				const auto right = Unit(Cross(up, palm));
				const float tipLen = tune::Get("wheel.tipLen", 8.0f);
				const int   tipAxis = std::clamp(static_cast<int>(tune::Get("wheel.tipAxis", 1.0f)), 0, 2);
				const auto  tip = tipNode->world.translate + Column(tipNode->world.rotate, tipAxis) * tipLen;
				const auto  rel = (tip - centre) * kCmPerUnit;
				in.tipX = rel.Dot(right), in.tipY = rel.Dot(up), in.tipOff = rel.Dot(palm);
				in.tipValid = rel.Length() < 40.0f;
				in.stickX = g_stickX, in.stickY = g_stickY;
				in.trigger = g_trigger[0] || g_trigger[1];
				in.grip = g_grip[0] || g_grip[1];
			}
			const auto out = g_wheel.Update(in);
			const bool text = g_set.face == Settings::Face::kHud || (g_set.face == Settings::Face::kWheel && g_draw.failed);  // the HUD-text fallback
			if (out.open && !g_wheelWasOpen) {
				g_lastHl = -1;
				if (g_set.face == Settings::Face::kBox) {
					ShowBox(segs);
				} else if (text) {
					ShowList(segs);
				}
			}
			g_wheelWasOpen = out.open;
			if (g_set.face == Settings::Face::kWheel) {
				if (out.open) {
					DrawShow(segs, out.highlight, stageX, stageY);
				} else {
					DrawHide();
				}
			}
			if (out.open && out.highlight != g_lastHl && out.highlight >= 0 && text) {
				const auto& l = g_slot[segs[out.highlight]];
				Hud(std::format("> {}: {}", l.name, MainText(l)));
			}
			g_lastHl = out.open ? out.highlight : -1;
			if (out.cancelled) {
				Hud("Loadout wheel closed");
				g_bot = BotWheel{};
			}
			if (out.confirmed >= 0 && out.confirmed < static_cast<int>(segs.size())) {
				RequestSwap(segs[out.confirmed], g_bot.slot >= 0 ? "bot wheel" : "wheel");
				g_bot = BotWheel{};
			}
		}

		// ---- other players' gear on their avatars ---------------------------------------------------------------------

		void DressAvatars()
		{
			const auto now = Now();
			for (auto& [sid, g] : g_gear) {
				auto* ref = avatars::BodyOf(sid);
				auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
				if (!actor || !actor->Is3DLoaded()) {
					continue;
				}
				// dress when the gear changed, when the body was made again, and now and then in case the engine put its outfit back on
				if (!g.dirty && g.dressedBody == actor->GetFormID() && now - g.checked < 2.0) {
					continue;
				}
				if (!g.dirty && g.dressedBody == actor->GetFormID() && SameArmour(actor, g.armour)) {
					g.checked = now;
					continue;
				}
				g.dirty = false;
				g.dressedBody = actor->GetFormID();
				g.checked = now;
				ApplyArmour(actor, g.armour, true);
				ApplyHands(actor, g.right, g.left, g.ammo, g.shout, true);
				logger::info("loadouts: dressed #{}'s avatar {:08X}: {} armour, hands {:08X} {:08X}", sid, actor->GetFormID(), g.armour.size(), g.right, g.left);
			}
		}

		void Handle(const sk::net::ModEvent& m)
		{
			std::istringstream ss(m.payload);
			std::vector<std::string> w;
			for (std::string t; ss >> t;) w.push_back(t);
			if (m.name == "saved" && w.size() >= 2) {
				const int slot = std::atoi(w[1].c_str());
				if (slot >= 0 && slot < kMax) g_slot[slot].synced = true;
			} else if (m.name == "refused" && w.size() >= 2) {
				logger::info("loadouts: refused {}: {}", w[0], w[1]);
				for (auto& r : g_recs) {
					if (r.req == w[0]) r.outcome = "refused " + w[1];
				}
				if (g_swap.on && g_swap.req == w[0] && w[1] == "early") {
					return;  // (our armour report was early: the timer is the server's; ours ends again below)
				}
				const std::string why = w[1] == "locked" ? "that kit has an item the campaign has not unlocked or that is being given" : w[1] == "not-held" ? "you no longer carry everything in it" : w[1] == "rate" ? "too fast" : w[1] == "busy" ? "still changing kit" : w[1];
				Hud("Loadout refused: " + why);
			} else if (m.name == "go" && w.size() >= 3) {
				Begin(std::atoi(w[1].c_str()), std::atof(w[2].c_str()), w[0]);
			} else if (m.name == "gear" && w.size() >= 7) {
				const auto sid = static_cast<std::uint16_t>(std::atoi(w[0].c_str()));
				if (sid == net::MyId()) {
					return;
				}
				Gear g;
				g.slot = w[1] == "-" ? -1 : std::atoi(w[1].c_str());
				g.right = ParseOne(w[2]), g.left = ParseOne(w[3]), g.ammo = ParseOne(w[4]), g.shout = ParseOne(w[5]);
				g.armour = ParseCsv(w[6]);
				g_gear[sid] = std::move(g);
			} else if (m.name == "hint") {
				Hint(m.payload);
			}
		}

		void Hello()
		{
			if (net::MyId() == 0) {
				return;
			}
			Send("hello", coop::Pid());
			for (int i = 0; i < kMax; ++i) {
				g_slot[i].synced = false;
				if (g_slot[i].set) SendSave(i);
			}
		}

		struct HitSink final : RE::BSTEventSink<RE::TESHitEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESHitEvent* a_e, RE::BSTEventSource<RE::TESHitEvent>*) override
			{
				if (a_e && a_e->target && a_e->target.get() == P()) {
					g_hitAt = Now();
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		HitSink g_hitSink;

		std::string SlotList()
		{
			std::string s;
			for (int i = 0; i < kMax; ++i) {
				if (g_slot[i].set) {
					s += std::format("[{}] '{}' {} ({}), {} armour{}{}  ", i, g_slot[i].name, MainText(g_slot[i]), lr::Name(StyleOfLoadout(g_slot[i])), g_slot[i].armour.size(), g_slot[i].stealth ? ", stealth" : "", g_slot[i].synced ? "" : " (not yet confirmed by the server)");
				}
			}
			return s.empty() ? "no loadouts saved" : s;
		}
	}  // namespace

	bool Enabled() { return gates::Get().loadouts; }

	void Install()
	{
		if (!Enabled()) {
			return;
		}
		if (!g_loaded) {
			Load();
		}
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESHitEvent>(&g_hitSink);
		}
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		g_newRun.Set();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (!Enabled() || a_event.ns != kNs) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void OnGameLoaded()
	{
		g_swap = Active{};
		g_wheel.Reset();
		g_gear.clear();
		g_ask.live = false;
		g_needHello = true;
	}

	void OnButton(const RE::ButtonEvent* a_event)
	{
		if (!Enabled()) {
			return;
		}
		using D = RE::INPUT_DEVICE;
		const auto dev = a_event->GetDevice();
		int        h = -1;
		if (dev == D::kVivePrimary || dev == D::kOculusPrimary || dev == D::kWMRPrimary) h = 1;
		if (dev == D::kViveSecondary || dev == D::kOculusSecondary || dev == D::kWMRSecondary) h = 0;
		if (h < 0) {
			return;
		}
		if (a_event->GetIDCode() == kTrigger) {
			g_trigger[h] = a_event->IsPressed() && a_event->Value() > 0.6f;
		} else if (a_event->GetIDCode() == kGrip) {
			g_grip[h] = a_event->IsPressed();
		}
	}

	// Called first in line (Plugin.cpp StickNamer, before the game's own handlers hear the event): the pointing hand's stick is read for the
	// wheel, and zeroed while the wheel is open so it does not also walk or turn the player.
	void OnStick(RE::ThumbstickEvent* a_event)
	{
		if (!Enabled()) {
			return;
		}
		using D = RE::INPUT_DEVICE;
		const auto dev = a_event->GetDevice();
		const bool pointingHand = g_set.handRight ? (dev == D::kViveSecondary || dev == D::kOculusSecondary || dev == D::kWMRSecondary)
		                                          : (dev == D::kVivePrimary || dev == D::kOculusPrimary || dev == D::kWMRPrimary);
		if (pointingHand) {
			g_stickX = a_event->xValue, g_stickY = a_event->yValue;
			ConsumeStick(a_event->xValue, a_event->yValue);
		}
	}

	void OnMenu(std::string_view a_menu, bool a_opening)
	{
		if (!Enabled() || a_menu != RE::FavoritesMenu::MENU_NAME) {
			return;
		}
		auto* ui = RE::UI::GetSingleton();
		auto  menu = ui ? ui->GetMenu(RE::FavoritesMenu::MENU_NAME) : RE::GPtr<RE::IMenu>{};
		g_favNote = std::format("FavoritesMenu {}: GameIsPaused={} menu.PausesGame={}", a_opening ? "opened" : "closed", ui && ui->GameIsPaused(), menu && menu->PausesGame());
		logger::info("loadouts: probe: {}", g_favNote);
	}

	void Update(float a_delta)
	{
		if (!Enabled()) {
			return;
		}
		if (!g_loaded) {
			Load();
		}
		auto* p = P();
		auto* ui = RE::UI::GetSingleton();
		if (!p || !p->Is3DLoaded() || !ui || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) || ui->IsMenuOpen(RE::MainMenu::MENU_NAME)) {
			return;
		}
		static std::uint16_t s_id = 0;
		if (net::MyId() != s_id) {  // joined or came back: say who we are and what we keep
			s_id = net::MyId();
			g_needHello = true;
		}
		if (g_needHello && net::MyId() != 0) {
			g_needHello = false;
			Hello();
		}
		std::deque<sk::net::ModEvent> in;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
			if (g_newRun.Take()) {
				newrun::Dropped("loadouts", g_gear.size());
				g_gear.clear();  // (by session number: another player's in the new run)
			}
		}
		for (const auto& m : in) {
			Handle(m);
		}
		DefinesDue();
		TickSwap();
		// the answer to a suggestion, a hint or the box list
		if (g_ask.live && g_ask.answer >= 0) {
			g_ask.live = false;
			const int ans = g_ask.answer;
			if (g_ask.slot == -2) {
				const int k = g_ask.button;
				if (k >= 0 && k < static_cast<int>(g_ask.boxSegs.size())) {
					RequestSwap(g_ask.boxSegs[k], "box");
				}
			} else if (ans == 1 && g_ask.slot >= 0) {
				if (g_ask.isHint) {
					RequestSwap(g_ask.slot, "hint");
				} else {
					g_slot[g_ask.slot].armour = g_ask.armour;
					SendSave(g_ask.slot);
					Hud(std::format("{}: armour updated", g_slot[g_ask.slot].name));
				}
			}
			g_ask.answer = -1;
		}
		WheelFrame(a_delta);
		DressAvatars();
	}

	// ---- the co-save ----------------------------------------------------------------------------------------------------

	void Revert()
	{
		std::scoped_lock l(g_lock);
		for (auto& s : g_slot) s = Loadout{};
		g_active = -1;
	}

	void Save(SKSE::SerializationInterface* a_intfc)
	{
		if (!Enabled()) {
			return;
		}
		std::string blob;
		{
			std::scoped_lock l(g_lock);
			for (int i = 0; i < kMax; ++i) {
				const auto& s = g_slot[i];
				if (s.set) {
					blob += std::format("{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n", i, Enc(s.name), One(s.right), One(s.left), One(s.ammo), One(s.shout), Csv(s.armour), Csv(s.potions), s.stealth ? 1 : 0, g_active == i ? 1 : 0);
				}
			}
		}
		a_intfc->WriteRecord(kRecordType, 1, blob.data(), static_cast<std::uint32_t>(blob.size()));
	}

	void Load(SKSE::SerializationInterface* a_intfc, std::uint32_t a_length)
	{
		if (a_length >= (1u << 20)) {
			return;
		}
		std::string blob(a_length, '\0');
		a_intfc->ReadRecordData(blob.data(), a_length);
		std::istringstream in(blob);
		Loadout            fresh[kMax];
		int                active = -1;
		for (std::string line; std::getline(in, line);) {
			std::vector<std::string> f;
			std::istringstream       ls(line);
			for (std::string c; std::getline(ls, c, '\t');) f.push_back(c);
			if (f.size() < 9) continue;
			const int i = std::atoi(f[0].c_str());
			if (i < 0 || i >= kMax) continue;
			auto& s = fresh[i];
			s.set = true;
			s.name = Dec(f[1]);
			s.right = ParseOne(f[2]), s.left = ParseOne(f[3]), s.ammo = ParseOne(f[4]), s.shout = ParseOne(f[5]);
			s.armour = ParseCsv(f[6]), s.potions = ParseCsv(f[7]);
			s.stealth = f[8] == "1";
			if (f.size() >= 10 && f[9] == "1") active = i;
		}
		std::scoped_lock l(g_lock);
		for (int i = 0; i < kMax; ++i) g_slot[i] = fresh[i];
		g_active = active;
	}

	// ---- dev and bots ---------------------------------------------------------------------------------------------------

	bool Dev(const std::string& a_args)
	{
		if (!Enabled()) {
			logger::info("loadouts: off ([Experimental] Loadouts=0)");
			return true;
		}
		if (!g_loaded) {
			Load();
		}
		std::istringstream in(a_args);
		std::string        verb;
		in >> verb;
		auto* p = P();
		if (verb == "save") {
			int slot = -1;
			in >> slot;
			std::string name;
			std::getline(in >> std::ws, name);
			bool stealth = false, quiet = false;
			for (bool again = true; again;) {  // trailing words: "stealth" marks the loadout, "quiet" skips the armour suggestion
				again = false;
				for (auto [word, flag] : { std::pair<const char*, bool*>{ " stealth", &stealth }, { " quiet", &quiet } }) {
					const std::string w = word;
					if (name.size() >= w.size() && name.substr(name.size() - w.size()) == w) {
						*flag = true, again = true;
						name.resize(name.size() - w.size());
					}
				}
			}
			if (!p || slot < 0 || slot >= g_set.slots) {
				logger::info("loadouts: save: no such slot");
				return true;
			}
			auto l = Capture(p, name, stealth);
			if (l.name.empty()) {
				l.name = std::format("{} {}", MainText(l), slot + 1);
			}
			const bool changed = !g_slot[slot].set || g_slot[slot].right != l.right || g_slot[slot].left != l.left;
			{
				std::scoped_lock lk(g_lock);
				g_slot[slot] = l;
			}
			logger::info("loadouts: saved slot {} '{}' ({}): {} armour pieces", slot, l.name, MainText(l), l.armour.size());
			Hud(std::format("Saved loadout {}: {}", slot + 1, l.name));
			Saved(slot, changed && !quiet);
		} else if (verb == "define") {
			// FIXTURE ("define <n> <name> <right|-> <left|-> <ammo|-> <armour,csv|->"): a loadout from form ids, the items added to the
			// inventory when missing (a scene's gear, noted in its summary); the same slot a saved loadout is.
			int slot = -1;
			std::string name, r, l2, am, ar;
			in >> slot >> name >> r >> l2 >> am >> ar;
			if (!p || slot < 0 || slot >= g_set.slots) {
				return true;
			}
			auto hex = [](const std::string& t) { return t == "-" ? 0u : static_cast<RE::FormID>(std::strtoul(t.c_str(), nullptr, 16)); };
			Loadout l;
			l.set = true;
			l.name = name;
			l.right = hex(r), l.left = hex(l2), l.ammo = hex(am);
			if (ar != "-") {
				std::istringstream as(ar);
				for (std::string t; std::getline(as, t, ',');) l.armour.push_back(hex(t));
			}
			// (topped up to n by the count, not by whether an entry exists: the checkpoint's player had an entry of 0 for the Iron Sword and the
			// iron arrows (its own start kit, gone), the old "no entry" test added nothing, and both read 0 at the save: gym batch-1108-1818)
			auto give = [&](RE::FormID f, int n) {
				auto* o = f ? RE::TESForm::LookupByID<RE::TESBoundObject>(f) : nullptr;
				if (!o) {
					return;
				}
				int have = 0;
				for (const auto& [b, c] : p->GetInventoryCounts([&](RE::TESBoundObject& b) { return &b == o; })) {
					have += c;
				}
				if (have < n) {
					p->AddObjectToContainer(o, nullptr, n - (std::max)(0, have), nullptr);
				}
			};
			give(l.right, 1), give(l.left, 1), give(l.ammo, 40);
			for (auto f : l.armour) give(f, 1);
			{
				std::scoped_lock lk(g_lock);
				g_slot[slot] = l;
			}
			logger::info("loadouts: defined slot {} '{}' ({}): {} armour pieces (fixture); held {}", slot, l.name, MainText(l), l.armour.size(), HeldWords(p, l));
			g_defineAt[slot] = Now();  // (the save goes once the pack shows the gear: DefinesDue, from Update)
			if (net::MyId() == 0) {
				g_defineAt[slot] = 0.0;  // (no server: nothing to save to; Hello sends it on joining)
			}
		} else if (verb == "drop") {
			int slot = -1;
			in >> slot;
			if (slot >= 0 && slot < kMax) {
				{
					std::scoped_lock lk(g_lock);
					g_slot[slot] = Loadout{};
				}
				if (net::MyId() != 0) Send("drop", std::format("{} {} {}", coop::Pid(), NextReq(), slot));
			}
		} else if (verb == "list") {
			logger::info("loadouts: {}", SlotList());
		} else if (verb == "swap") {
			int slot = -1;
			in >> slot;
			if (slot >= 0 && slot < kMax && net::MyId() != 0 && (g_defineAt[slot] > 0.0 || (g_slot[slot].set && !g_slot[slot].synced))) {
				g_deferredSwap = DeferredSwap{ slot, Now() + kDefineWait + 3.0, "console" };  // (the server has not saved that slot yet: it would say empty)
				logger::info("loadouts: swap to slot {} waits for the server to save it", slot);
			} else {
				RequestSwap(slot, "console");
			}
		} else if (verb == "wheel") {
			int slot = -1;
			std::string flag;
			in >> slot >> flag;
			g_bot = BotWheel{ slot, 0.0, flag == "stick" };
			g_stickTest = StickTest{};
			g_wheel.Reset();
			logger::info("loadouts: wheel: a bot's glance, fingertip over slot {} and trigger", slot);
		} else if (verb == "suggest") {
			int slot = -1;
			in >> slot;
			Suggest(slot, true);
		} else if (verb == "hint") {
			std::string tags;
			in >> tags;
			Hint(tags);
		} else if (verb == "combat") {
			std::string v;
			in >> v;
			g_forceCombat = v == "on" ? 1 : v == "off" ? 0 : -1;  // FIXTURE: the scene's summary says so
			logger::info("loadouts: combat claim {}", v == "on" ? "forced on (fixture)" : v == "off" ? "forced off (fixture)" : "the game's own");
		} else if (verb == "avatars") {
			logger::info("loadouts: avatars: {}", Json());
		} else if (verb == "pause") {
			logger::info("loadouts: probe: {}", g_favNote.empty() ? "the Favorites menu has not been opened this session" : g_favNote);
		} else {
			logger::info("loadouts: !loadout save <n> [name] [stealth] | drop <n> | list | swap <n> | wheel <n> | suggest <n> | hint <tags> | combat on|off|auto | avatars | pause");
		}
		return true;
	}

	std::string Json()
	{
		if (!Enabled()) {
			return "{\"on\":false}";
		}
		std::string slots, recs, avs;
		for (int i = 0; i < kMax; ++i) {
			const auto& s = g_slot[i];
			if (!s.set) continue;
			std::string armour;
			for (auto f : s.armour) armour += std::format("{}\"{:08X}\"", armour.empty() ? "" : ",", f);
			slots += std::format("{}{{\"slot\":{},\"name\":\"{}\",\"right\":\"{:08X}\",\"left\":\"{:08X}\",\"ammo\":\"{:08X}\",\"armour\":[{}],\"synced\":{}}}", slots.empty() ? "" : ",", i, JsonEsc(s.name), s.right, s.left, s.ammo, armour, s.synced);
		}
		for (const auto& r : g_recs) {
			recs += std::format("{}{{\"req\":\"{}\",\"slot\":{},\"combat\":{},\"secs\":{:.2f},\"start\":{},\"weapons\":{},\"armour\":{},\"outcome\":\"{}\"}}", recs.empty() ? "" : ",", r.req, r.slot, r.combat, r.secs, r.startMs, r.weaponsMs, r.armourMs, JsonEsc(r.outcome));
		}
		for (const auto& [sid, g] : g_gear) {
			auto* ref = avatars::BodyOf(sid);
			auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
			std::string worn, want;
			if (actor) {
				for (auto f : WornSet(actor)) worn += std::format("{}\"{:08X}\"", worn.empty() ? "" : ",", f);
			}
			for (auto f : g.armour) want += std::format("{}\"{:08X}\"", want.empty() ? "" : ",", f);
			const auto hand = [&](bool left) { auto* e = actor ? actor->GetEquippedObject(left) : nullptr; return e ? e->GetFormID() : 0u; };
			avs += std::format("{}\"{}\":{{\"body\":{},\"worn\":[{}],\"want\":[{}],\"right\":\"{:08X}\",\"left\":\"{:08X}\",\"wantRight\":\"{:08X}\",\"wantLeft\":\"{:08X}\",\"slot\":{}}}", avs.empty() ? "" : ",", sid, actor != nullptr, worn, want, hand(false), hand(true), g.right, g.left, g.slot);
		}
		std::string worn;
		if (auto* p = P()) {
			for (auto f : WornSet(p)) worn += std::format("{}\"{:08X}\"", worn.empty() ? "" : ",", f);
		}
		return std::format("{{\"on\":true,\"active\":{},\"swapping\":{},\"worn\":[{}],\"slots\":[{}],\"swaps\":[{}],\"avatars\":{{{}}},\"favorites\":\"{}\",\"wheel\":{},\"stickConsumed\":{},\"stickTest\":{}}}", g_active, g_swap.on, worn, slots, recs, avs, JsonEsc(g_favNote), DrawJson(), g_stickConsumed, StickTestJson());
	}
}
