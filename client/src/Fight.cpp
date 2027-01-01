#include "Fight.h"

#include "Attack.h"
#include "Avatars.h"
#include "CombatFx.h"
#include "Gates.h"
#include "StatePipe.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <filesystem>
#include <fstream>
#include <mutex>
#include <unordered_map>
#include <vector>

namespace shieldkin::fight
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		const Clock::time_point g_t0 = Clock::now();
		double Now() { return std::chrono::duration<double>(Clock::now() - g_t0).count(); }

		constexpr float kRange = 3000.0f;
		constexpr int   kFoes = 3;
		// (bystanders: living NPCs near us that are no foe, where a stroke could land; combat_obs.bystander_in_swing)
		constexpr float kNearRange = 400.0f;
		constexpr int   kNear = 4;
		constexpr double kFast = 1.0 / 18.0, kSlow = 0.5;

		bool        g_on = false;
		std::string g_path;
		double      g_last = -10.0;
		std::uint32_t g_frame = 0;

		// A hostile's animation graph: the events that say what it is doing beyond its attack state (power attack, stagger). Kept per actor id.
		struct Track
		{
			bool   sunk = false;
			double sunkAt = -100.0;
			int    lastAtk = 0;
			double atkSince = -1.0;  // when its attack state left "none"
			bool   power = false;
			double staggerAt = -100.0;
			double bashAt = -100.0;
			double seen = 0.0;
		};
		std::unordered_map<RE::FormID, Track> g_track;
		std::mutex                            g_lock;

		float Av(RE::Actor* a, RE::ActorValue v);

		struct FoeSink : RE::BSTEventSink<RE::BSAnimationGraphEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::BSAnimationGraphEvent* e, RE::BSTEventSource<RE::BSAnimationGraphEvent>*) override
			{
				if (!e || !e->holder) {
					return RE::BSEventNotifyControl::kContinue;
				}
				std::lock_guard lk(g_lock);
				auto            it = g_track.find(e->holder->GetFormID());
				if (it == g_track.end()) {
					return RE::BSEventNotifyControl::kContinue;
				}
				const std::string_view tag = e->tag.c_str() ? e->tag.c_str() : "";
				auto&                  t = it->second;
				if (tag.find("ttack") != std::string_view::npos || tag.find("Attack") != std::string_view::npos || tag.find("ash") != std::string_view::npos || tag.find("lock") != std::string_view::npos || tag.find("tagger") != std::string_view::npos ||
					tag.find("ecoil") != std::string_view::npos || tag == "HitFrame" || tag.find("owRelease") != std::string_view::npos) {
					// the bandit's own animation events, timed with the combat log's clock and placed against the player (the arena's enemy AI is fitted to these)
					auto* pl = RE::PlayerCharacter::GetSingleton();
					auto* ac = e->holder->As<RE::Actor>();
					float dist = -1.0f, bear = 0.0f;
					if (pl && ac) {
						const auto d = ac->GetPosition() - pl->GetPosition();
						dist = std::sqrt(d.x * d.x + d.y * d.y);
						bear = std::atan2(-d.x, -d.y) - ac->GetAngleZ();   // the player seen from the bandit (0 = it faces the player)
						while (bear > 3.14159265f) bear -= 6.2831853f;
						while (bear < -3.14159265f) bear += 6.2831853f;
					}
					combatfx::Log("foe", std::format("\"id\":\"{:08X}\",\"tag\":\"{}\",\"dist\":{:.0f},\"bear\":{:.2f},\"blocking\":{},\"hp\":{:.1f},\"age\":{:.3f}", e->holder->GetFormID(), std::string(tag), dist, bear,
						ac ? ac->IsBlocking() : false, ac ? Av(ac, RE::ActorValue::kHealth) : 0.0f, t.atkSince >= 0.0 ? Now() - t.atkSince : -1.0));
				}
				if (tag.find("attackPowerStart") != std::string_view::npos || tag.find("PowerAttack") != std::string_view::npos) {
					t.power = true;
				} else if (tag == "attackStart" || tag.rfind("attackStart", 0) == 0) {
					t.power = false;
				} else if (tag == "bashStart") {
					t.bashAt = Now();
				} else if (tag.find("staggerStart") != std::string_view::npos || tag.find("recoilStart") != std::string_view::npos || tag == "StaggerStart") {
					t.staggerAt = Now();
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		FoeSink g_sink;

		std::string Esc(const char* s)
		{
			std::string o;
			for (const char* c = s ? s : ""; *c; ++c) {
				if (*c == '"' || *c == '\\') {
					o += '\\';
				}
				o += static_cast<unsigned char>(*c) < 0x20 ? ' ' : *c;
			}
			return o;
		}

		float Av(RE::Actor* a, RE::ActorValue v) { return a ? a->AsActorValueOwner()->GetActorValue(v) : 0.0f; }

		RE::ActorValue SkillOf(int a_wtype)
		{
			switch (a_wtype) {
			case 5:
			case 6:
				return RE::ActorValue::kTwoHanded;
			case 7:
			case 9:
				return RE::ActorValue::kArchery;
			default:
				return RE::ActorValue::kOneHanded;
			}
		}

		// one equipped thing as JSON
		std::string Item(RE::Actor* a, RE::TESForm* o)
		{
			if (!o) {
				return "{\"kind\":\"none\"}";
			}
			if (auto* w = o->As<RE::TESObjectWEAP>()) {
				const int wt = static_cast<int>(w->GetWeaponType());
				return std::format("{{\"kind\":\"weapon\",\"id\":\"{:08X}\",\"wt\":{},\"dmg\":{},\"skill\":{:.1f},\"speed\":{:.3f},\"reach\":{:.3f},\"stagger\":{:.3f},\"two\":{}}}", w->GetFormID(), wt,
					w->GetAttackDamage(), Av(a, SkillOf(wt)), w->GetSpeed(), w->GetReach(), w->GetStagger(), w->IsTwoHandedSword() || w->IsTwoHandedAxe() || w->IsBow() || w->IsCrossbow());
			}
			if (auto* sp = o->As<RE::SpellItem>()) {
				const float mag = sp->effects.empty() || !sp->effects[0] ? 0.0f : sp->effects[0]->effectItem.magnitude;
				return std::format("{{\"kind\":\"spell\",\"id\":\"{:08X}\",\"cost\":{:.2f},\"charge\":{:.2f},\"mag\":{:.2f},\"stream\":{},\"self\":{}}}", sp->GetFormID(), sp->CalculateMagickaCost(a), sp->GetChargeTime(), mag,
					sp->GetCastingType() == RE::MagicSystem::CastingType::kConcentration, sp->GetDelivery() == RE::MagicSystem::Delivery::kSelf);
			}
			if (auto* ar = o->As<RE::TESObjectARMO>()) {
				return std::format("{{\"kind\":\"armor\",\"id\":\"{:08X}\",\"shield\":{},\"rating\":{:.1f}}}", ar->GetFormID(), ar->IsShield(), ar->GetArmorRating());
			}
			return std::format("{{\"kind\":\"other\",\"id\":\"{:08X}\"}}", o->GetFormID());
		}

		int Arrows(RE::PlayerCharacter* p)
		{
			auto* ammo = p->GetCurrentAmmo();
			if (!ammo) {
				return 0;
			}
			auto inv = p->GetInventoryCounts([&](RE::TESBoundObject& o) { return &o == ammo; });
			auto it = inv.find(ammo);
			return it == inv.end() ? 0 : it->second;
		}

		// the player's active magic effects (a burn, a poison, a drink's restore, a ward): name, magnitude, who cast it, archetype, effect and spell ids; abilities left out; at most 16
		std::string Effects(RE::Actor* a)
		{
			std::string out;
			int         n = 0;
			auto*       mt = a->AsMagicTarget();
			if (!mt) {
				return "[]";
			}
			// (VR keeps a lockless list that GetActiveEffectList() does not return: walked with VisitActiveEffects, which the earlier code never did, so this list was always empty)
			mt->VisitActiveEffects([&](RE::ActiveEffect* ae) {
				if (!ae || n >= 16) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				if (ae->spell && ae->spell->GetSpellType() == RE::MagicSystem::SpellType::kAbility) {  // (permanent abilities, perks' and racial: dozens on the player; they would crowd the timed effects out)
					return RE::BSContainer::ForEachResult::kContinue;
				}
				auto* base = ae->GetBaseObject();
				auto  c = ae->caster.get();
				out += std::format("{}{{\"n\":\"{}\",\"m\":{:.2f},\"t\":{:.1f},\"d\":{:.1f},\"c\":\"{:08X}\",\"hostile\":{},\"a\":{},\"id\":\"{:08X}\",\"sp\":\"{:08X}\"}}", n ? "," : "", Esc(base ? base->GetName() : ""),
					ae->magnitude, ae->elapsedSeconds, ae->duration, c ? c->GetFormID() : 0u, base && base->IsHostile(), base ? static_cast<int>(base->GetArchetype()) : -1, base ? base->GetFormID() : 0u,
					ae->spell ? ae->spell->GetFormID() : 0u);
				++n;
				return RE::BSContainer::ForEachResult::kContinue;
			});
			return "[" + out + "]";
		}

		// fire and other hazards lying near the player (the spells leave them): a count within 600 and the nearest, refreshed 4 times a second
		std::string Hazards(RE::PlayerCharacter* p, double now)
		{
			static double      s_at = -10.0;
			static std::string s_json = "{\"n\":0,\"nearest\":-1,\"in\":0}";
			if (now - s_at < 0.25) {
				return s_json;
			}
			s_at = now;
			int   n = 0, in = 0;
			float nearest = -1.0f;
			if (auto* cell = p->GetParentCell()) {
				cell->ForEachReferenceInRange(p->GetPosition(), 1500.0f, [&](RE::TESObjectREFR* r) {
					if (r && r->GetFormType() == RE::FormType::PlacedHazard && !r->IsDeleted() && !r->IsDisabled()) {
						const float d = r->GetPosition().GetDistance(p->GetPosition());
						++n;
						in += d < 150.0f ? 1 : 0;
						nearest = nearest < 0.0f ? d : (std::min)(nearest, d);
					}
					return RE::BSContainer::ForEachResult::kContinue;
				});
			}
			s_json = std::format("{{\"n\":{},\"nearest\":{:.0f},\"in\":{}}}", n, nearest, in);
			return s_json;
		}

		int Pieces(RE::Actor* a)  // worn armour pieces (the sim's armour reduction adds 3% a piece)
		{
			int n = 0;
			for (auto slot : { RE::BGSBipedObjectForm::BipedObjectSlot::kHead, RE::BGSBipedObjectForm::BipedObjectSlot::kBody, RE::BGSBipedObjectForm::BipedObjectSlot::kHands,
					 RE::BGSBipedObjectForm::BipedObjectSlot::kFeet }) {
				n += a->GetWornArmor(slot) != nullptr ? 1 : 0;
			}
			return n;
		}

		bool Casting(RE::Actor* a)
		{
			for (auto src : { RE::MagicSystem::CastingSource::kRightHand, RE::MagicSystem::CastingSource::kLeftHand }) {
				auto* c = a->GetMagicCaster(src);
				if (c && (c->state.get() == RE::MagicCaster::State::kCharging || c->state.get() == RE::MagicCaster::State::kCasting || c->state.get() == RE::MagicCaster::State::kReady) && c->currentSpell) {
					return true;
				}
			}
			return false;
		}

		// the strongest active effect of an archetype on an actor: its magnitude and the seconds it has left ({0, 0} when none)
		std::pair<float, float> Arch(RE::Actor* a, RE::EffectSetting::Archetype a_arch)
		{
			std::pair<float, float> best{ 0.0f, 0.0f };
			auto*                   mt = a ? a->AsMagicTarget() : nullptr;
			if (!mt) {
				return best;
			}
			mt->VisitActiveEffects([&](RE::ActiveEffect* ae) {
				auto* base = ae ? ae->GetBaseObject() : nullptr;
				if (base && base->GetArchetype() == a_arch && ae->magnitude >= best.first) {
					best = { ae->magnitude, (std::max)(0.0f, ae->duration - ae->elapsedSeconds) };
				}
				return RE::BSContainer::ForEachResult::kContinue;
			});
			return best;
		}

		// what the player's magic stands on (docs/sim/COMBAT-PARITY.md, "Magic facts"): the ward and the regeneration inputs, the resistances, each hand's spell and caster,
		// and the player's commanded / summoned actors (several signals, as the VR build's process offsets are not all checked: summoned by the player, the commanded flag, the commanding actor)
		std::string Magic(RE::PlayerCharacter* p)
		{
			std::string hands;
			for (bool left : { false, true }) {
				auto* eq = p->GetEquippedObject(left);
				auto* sp = eq ? eq->As<RE::SpellItem>() : nullptr;
				auto* c = p->GetMagicCaster(left ? RE::MagicSystem::CastingSource::kLeftHand : RE::MagicSystem::CastingSource::kRightHand);
				hands += std::format("{}{{\"spell\":\"{:08X}\",\"ctype\":{},\"school\":{},\"charge\":{:.3f},\"cost\":{:.3f},\"stored\":{},\"cstate\":{},\"ctimer\":{:.3f},\"ccost\":{:.3f},\"cspell\":\"{:08X}\",\"dual\":{}}}",
					left ? "," : "", sp ? sp->GetFormID() : 0u, sp ? static_cast<int>(sp->GetCastingType()) : -1, sp ? static_cast<int>(sp->GetAssociatedSkill()) : -1, sp ? sp->GetChargeTime() : 0.0f,
					sp ? sp->CalculateMagickaCost(p) : 0.0f, sp ? sp->data.costOverride : 0, c ? static_cast<int>(c->state.get()) : -1, c ? c->castingTimer : 0.0f, c ? c->currentSpellCost : 0.0f,
					c && c->currentSpell ? c->currentSpell->GetFormID() : 0u, c && c->GetIsDualCasting());
			}
			std::string summons;
			int         n = 0;
			if (auto* pl = RE::ProcessLists::GetSingleton()) {
				for (const auto& h : pl->highActorHandles) {
					auto a = h.get();
					if (!a || a.get() == p || n >= 6) {
						continue;
					}
					auto       cmd = a->GetCommandingActor();
					const bool byPlayer = a->IsSummonedByPlayer(), flag = a->IsCommandedActor(), mine = cmd && cmd.get() == p;
					if (!byPlayer && !(flag && mine)) {
						continue;
					}
					summons += std::format("{}{{\"id\":\"{:08X}\",\"name\":\"{}\",\"hp\":{:.1f},\"hpmax\":{:.1f},\"dist\":{:.0f},\"alive\":{},\"level\":{},\"by_player\":{},\"flag\":{},\"mine\":{}}}", n ? "," : "",
						a->GetFormID(), Esc(a->GetName()), Av(a.get(), RE::ActorValue::kHealth), (std::max)(1.0f, a->GetActorValueMax(RE::ActorValue::kHealth)), a->GetPosition().GetDistance(p->GetPosition()),
						!a->IsDead(), a->GetLevel(), byPlayer, flag, mine);
					++n;
				}
			}
			return std::format("{{\"ward\":{:.2f},\"mp_rate\":{:.3f},\"mp_rate_mult\":{:.3f},\"level\":{},\"resist\":{{\"fire\":{:.1f},\"frost\":{:.1f},\"shock\":{:.1f},\"magic\":{:.1f}}},"
							   "\"hands\":[{}],\"summons\":[{}]}}",
				Av(p, RE::ActorValue::kWardPower), Av(p, RE::ActorValue::kMagickaRate), Av(p, RE::ActorValue::kMagickaRateMult), p->GetLevel(), Av(p, RE::ActorValue::kResistFire),
				Av(p, RE::ActorValue::kResistFrost), Av(p, RE::ActorValue::kResistShock), Av(p, RE::ActorValue::kResistMagic), hands, summons);
		}

		std::string Foe(RE::Actor* a, RE::PlayerCharacter* p, double now, float dist)
		{
			const auto  id = a->GetFormID();
			const int   atk = static_cast<int>(a->AsActorState()->GetAttackState());
			Track       tr;
			{
				std::lock_guard lk(g_lock);
				auto&           t = g_track[id];
				t.seen = now;
				if (!t.sunk || now - t.sunkAt > 5.0) {
					t.sunk = a->AddAnimationGraphEventSink(&g_sink) || t.sunk;
					t.sunkAt = now;
				}
				if (atk != 0 && t.lastAtk == 0) {
					t.atkSince = now;
					t.power = false;
					// (a power attack's event comes with the attack's first frames; read on the next writes)
				}
				if (atk == 0) {
					t.atkSince = -1.0;
				}
				t.lastAtk = atk;
				tr = t;
			}
			auto* r = a->GetEquippedObject(false);
			auto* l = a->GetEquippedObject(true);
			auto* rw = r ? r->As<RE::TESObjectWEAP>() : nullptr;
			auto* lw = l ? l->As<RE::TESObjectWEAP>() : nullptr;
			auto* la = l ? l->As<RE::TESObjectARMO>() : nullptr;
			const int  spell = [&] {
				for (auto* o : { r, l }) {
					if (auto* sp = o ? o->As<RE::SpellItem>() : nullptr) {
						if (sp->GetDelivery() != RE::MagicSystem::Delivery::kSelf) {
							return sp->GetCastingType() == RE::MagicSystem::CastingType::kConcentration ? 2 : 1;
						}
					}
				}
				return 0;
			}();
			const auto  pos = a->GetPosition();
			const float hpmax = (std::max)(1.0f, a->GetActorValueMax(RE::ActorValue::kHealth));
			auto*       race = a->GetRace();
			const bool  npc = race && race->HasKeywordString("ActorTypeNPC");
			const float dz = pos.z - p->GetPositionZ();
			const auto  calm = Arch(a, RE::EffectSetting::Archetype::kCalm), fear = Arch(a, RE::EffectSetting::Archetype::kDemoralize);
			return std::format("{{\"id\":\"{:08X}\",\"name\":\"{}\",\"pos\":[{:.1f},{:.1f},{:.1f}],\"yaw\":{:.4f},\"dist\":{:.1f},\"dz\":{:.1f},\"hp\":{:.1f},\"hpmax\":{:.1f},\"atk\":{},\"atk_age\":{:.3f},\"power\":{},"
							   "\"guard\":{},\"stagger\":{},\"stagger_age\":{:.3f},\"bash_age\":{:.3f},\"cast\":{},\"spell\":{},\"drawn\":{},\"shield\":{},\"wt\":{},\"lwt\":{},\"wspeed\":{:.3f},\"wreach\":{:.3f},\"npc\":{},\"combat\":{},\"level\":{},\"calm\":{:.1f},\"calm_left\":{:.1f},\"fear\":{:.1f},\"fear_left\":{:.1f},\"frenzy\":{:.1f},\"speed\":{:.1f}}}",
				id, Esc(a->GetName()), pos.x, pos.y, pos.z, a->GetAngleZ(), dist, dz, Av(a, RE::ActorValue::kHealth), hpmax, atk, tr.atkSince >= 0.0 ? now - tr.atkSince : -1.0, tr.power, a->IsBlocking(),
				a->AsActorState()->IsStaggered(), now - tr.staggerAt < 5.0 ? now - tr.staggerAt : -1.0, now - tr.bashAt < 5.0 ? now - tr.bashAt : -1.0, Casting(a), spell, a->AsActorState()->IsWeaponDrawn(),
				la && la->IsShield(), rw ? static_cast<int>(rw->GetWeaponType()) : -1, lw ? static_cast<int>(lw->GetWeaponType()) : -1, rw ? rw->GetSpeed() : 1.0f, rw ? rw->GetReach() : 0.0f, npc, a->IsInCombat() || fights::InGroup(id), a->GetLevel(), calm.first, calm.second, fear.first, fear.second,
					Arch(a, RE::EffectSetting::Archetype::kFrenzy).first, Av(a, RE::ActorValue::kSpeedMult));
		}

		void Write(double now)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (!p || !p->Is3DLoaded()) {
				return;
			}
			std::vector<std::pair<float, RE::Actor*>> foes;
			std::vector<std::pair<float, RE::Actor*>> nearby;  // (no foe, alive, not a player's body, within kNearRange)
			if (auto* pl = RE::ProcessLists::GetSingleton()) {
				const auto me = p->GetPosition();
				for (const auto& h : pl->highActorHandles) {
					auto a = h.get();
					if (!a || a.get() == p || a->IsDead() || a->IsDisabled()) {
						continue;
					}
					// ([Experimental] FoesHereOnly, mq-run round 127 leg 7) only actors in our player's space with their 3D loaded: right after a trip
					// the place left behind's actors are still in the high-process list at their old coordinates (the host fought a Flame Atronach
					// "638 away" in Riverwood, a foe of the place it had left, and struck a Chicken beside it)
					if (gates::Get().foesHereOnly && (!a->Is3DLoaded() || a->GetWorldspace() != p->GetWorldspace() ||
														 (!p->GetWorldspace() && a->GetParentCell() != p->GetParentCell()))) {
						continue;
					}
					const float d = a->GetPosition().GetDistance(me);
					// (a foe the server fights us with is one whatever its puppet's own hostility: stall-mq103-100-take's boss, fights::InGroup)
					// (and a townsperson only this engine calls hostile is not: the party's word, statepipe::PartyFoe (TownCalm), as the eyes and
					// the senses read it. batch-1120-1437: this file still took the engine's IsHostileToActor, and the host's combat brain fought
					// Hod a second after TownCalm had put Riverwood right; its blows were a real assault, and the town turned on the host again)
					if (d > kRange || !(statepipe::PartyFoe(a.get()) || fights::InGroup(a->GetFormID()))) {
						// (a bystander: the player's melee hits whoever is nearest the cone's axis (docs/re/COMBAT.md 8), and a neutral NPC
						// reports the first hit as an assault (AI.md 19.4). stall-mq104-70-kill batch-1125-1118: Bjorn's stroke at Mirmulnir
						// landed on the Whiterun Guard 000D8C58 fighting beside it, violent 40, and the party was arrested before the kill.
						// The pilot holds a stroke with one of these in its path, as a person does)
						if (d <= kNearRange && !avatars::IsBody(a.get())) {
							nearby.emplace_back(d, a.get());
						}
						continue;
					}
					foes.emplace_back(d, a.get());
				}
			}
			std::sort(foes.begin(), foes.end(), [](auto& x, auto& y) { return x.first < y.first; });
			std::string fs;
			for (int i = 0; i < kFoes && i < static_cast<int>(foes.size()); ++i) {
				fs += (i ? "," : "") + Foe(foes[i].second, p, now, foes[i].first);
			}
			std::sort(nearby.begin(), nearby.end(), [](auto& x, auto& y) { return x.first < y.first; });
			std::string ns;
			for (int i = 0; i < kNear && i < static_cast<int>(nearby.size()); ++i) {
				const auto q = nearby[i].second->GetPosition();
				ns += std::format("{}{{\"id\":\"{:08X}\",\"pos\":[{:.1f},{:.1f},{:.1f}],\"dist\":{:.1f}}}", i ? "," : "", nearby[i].second->GetFormID(), q.x, q.y, q.z,
					nearby[i].first);
			}
			std::string dead;   // the tracked hostiles that are dead now (a killed bandit is no longer in the list above)
			{
				std::vector<RE::FormID> ids;
				{
					std::lock_guard lk(g_lock);
					for (auto& [id, t] : g_track) {
						ids.push_back(id);
					}
				}
				for (auto id : ids) {
					auto* ac = RE::TESForm::LookupByID<RE::Actor>(id);
					if (ac && ac->IsDead()) {
						dead += std::format("{}\"{:08X}\"", dead.empty() ? "" : ",", id);
					}
				}
			}
			{  // (the tracks of actors not seen for a while)
				std::lock_guard lk(g_lock);
				for (auto it = g_track.begin(); it != g_track.end();) {
					it = now - it->second.seen > 30.0 ? g_track.erase(it) : std::next(it);
				}
			}
			const auto  pos = p->GetPosition();
			const auto* st = p->AsActorState();
			const auto  json = std::format(
				"{{\"t\":{},\"frame\":{},\"me\":{{\"pos\":[{:.1f},{:.1f},{:.1f}],\"yaw\":{:.4f},\"hp\":{:.2f},\"hpmax\":{:.2f},\"st\":{:.2f},\"stmax\":{:.2f},\"mp\":{:.2f},\"mpmax\":{:.2f},\"armor\":{:.1f},"
				"\"pieces\":{},\"effects\":{},\"hazards\":{},\"stagger\":{},\"drawn\":{},\"atk\":{},\"blocking\":{},\"arrows\":{},\"dead\":{}}},\"hands\":[{},{}],\"drv\":{},\"foes\":[{}],\"near\":[{}],\"dead\":[{}],\"magic\":{}}}\n",
				std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::system_clock::now().time_since_epoch()).count(), ++g_frame, pos.x, pos.y, pos.z, p->GetAngleZ(), Av(p, RE::ActorValue::kHealth),
				p->GetActorValueMax(RE::ActorValue::kHealth), Av(p, RE::ActorValue::kStamina), p->GetActorValueMax(RE::ActorValue::kStamina), Av(p, RE::ActorValue::kMagicka),
				p->GetActorValueMax(RE::ActorValue::kMagicka), Av(p, RE::ActorValue::kDamageResist), Pieces(p), Effects(p), Hazards(p, now), st->IsStaggered(), st->IsWeaponDrawn(), static_cast<int>(st->GetAttackState()), p->IsBlocking(), Arrows(p),
				p->IsDead(), Item(p, p->GetEquippedObject(false)), Item(p, p->GetEquippedObject(true)), attack::StateJson(), fs, ns, dead, Magic(p));
			const std::string tmp = g_path + ".tmp";
			{
				std::ofstream(tmp, std::ios::trunc) << json;
			}
			std::error_code ec;
			std::filesystem::rename(tmp, g_path, ec);
		}
	}

	void Start()
	{
		const char* name = std::getenv("SHIELDKIN_NAME");
		const char* ini = "Data/SKSE/Plugins/ShieldKin.ini";
		g_on = (name && *name) || GetPrivateProfileIntA("Test", "Senses", GetPrivateProfileIntA("Test", "Eyes", 0, ini), ini) != 0;
		if (!g_on) {
			return;
		}
		g_path = name && *name ? std::format("Data/SKSE/Plugins/ShieldKin-fight-{}.json", name) : "Data/SKSE/Plugins/ShieldKin-fight.json";
		logger::info("fight: the bot's combat senses go to {}", g_path);
	}

	void Update(float)
	{
		if (!g_on) {
			return;
		}
		const double now = Now();
		if (now - g_last < (attack::Active() ? kFast : kSlow)) {
			return;
		}
		g_last = now;
		try {
			Write(now);
		} catch (...) {
		}
	}
}
