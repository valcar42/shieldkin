#include "CombatFx.h"
#include "FormFactory.h"

#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <fstream>
#include <mutex>
#include <sstream>
#include <vector>

#undef GetObject  // windows.h maps it to GetObjectA

namespace shieldkin::combatfx
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		const Clock::time_point g_t0 = Clock::now();

		std::mutex    g_lock;
		std::ofstream g_out;
		bool          g_trial = false;
		bool          g_animSink = false;
		std::string   g_trialName;
		RE::FormID    g_target = 0;
		std::vector<RE::NiPointer<RE::TESObjectREFR>> g_spawned;
		std::uint64_t g_seq = 0;
		RE::NiPoint3  g_wantPos{};
		double        g_wantUntil = 0.0;  // the target is held at its spawn spot this long (a first spawn once ended 1300 units away)

		double Now()
		{
			return std::chrono::duration<double>(Clock::now() - g_t0).count();
		}

		std::string Esc(const std::string& s)
		{
			std::string o;
			for (char c : s) {
				if (c == '"' || c == '\\') {
					o += '\\';
				}
				o += (c == '\n' || c == '\r') ? ' ' : c;
			}
			return o;
		}

		// body: the JSON members after "k", no braces
		void Emit(const char* a_kind, const std::string& a_body)
		{
			std::lock_guard lk(g_lock);
			if (!g_out.is_open()) {
				g_out.open("Data/SKSE/Plugins/ShieldKin-combatfx.jsonl", std::ios::app);
			}
			// (the gym's three games share one Data folder and so this one file: each line names its game, SHIELDKIN_NAME, so a run's
			// slice of it, which the gym keeps (gym.sh: combatfx.jsonl.gz), reads per bot; mq-run round 78)
			static const std::string who = [] {
				const char* n = std::getenv("SHIELDKIN_NAME");
				return n && *n ? std::format(",\"who\":\"{}\"", Esc(n)) : std::string();
			}();
			g_out << std::format("{{\"k\":\"{}\",\"t\":{:.4f},\"n\":{}{}{}{}}}\n", a_kind, Now(), ++g_seq, who, a_body.empty() ? "" : ",", a_body);
			g_out.flush();
		}

		float Av(RE::Actor* a, RE::ActorValue v)
		{
			return a ? a->AsActorValueOwner()->GetActorValue(v) : -1.0f;
		}

		std::string Vec(const RE::NiPoint3& p)
		{
			return std::format("[{:.2f},{:.2f},{:.2f}]", p.x, p.y, p.z);
		}

		std::string NodePos(RE::NiAVObject* n)
		{
			return n ? Vec(n->world.translate) : "null";
		}

		RE::Actor* Target()
		{
			return g_target ? RE::TESForm::LookupByID<RE::Actor>(g_target) : nullptr;
		}

		std::string WeaponJson(RE::TESForm* o)
		{
			auto* w = o ? o->As<RE::TESObjectWEAP>() : nullptr;
			if (!w) {
				return o ? std::format("{{\"id\":\"{:08X}\",\"name\":\"{}\"}}", o->GetFormID(), Esc(o->GetName())) : "null";
			}
			return std::format("{{\"id\":\"{:08X}\",\"name\":\"{}\",\"type\":{},\"damage\":{},\"speed\":{:.3f},\"reach\":{:.3f},\"stagger\":{:.3f}}}",
				w->GetFormID(), Esc(w->GetName()), static_cast<int>(w->GetWeaponType()), w->GetAttackDamage(), w->GetSpeed(), w->GetReach(), w->GetStagger());
		}

		struct HitSink : RE::BSTEventSink<RE::TESHitEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESHitEvent* e, RE::BSTEventSource<RE::TESHitEvent>*) override
			{
				if (!e) {
					return RE::BSEventNotifyControl::kContinue;
				}
				auto* player = RE::PlayerCharacter::GetSingleton();
				auto* tgt = e->target ? e->target->As<RE::Actor>() : nullptr;
				const auto fl = e->flags;
				auto* src = RE::TESForm::LookupByID(e->source);
				Emit("hit", std::format("\"cause\":\"{:08X}\",\"cause_name\":\"{}\",\"target\":\"{:08X}\",\"target_name\":\"{}\",\"source\":\"{:08X}\",\"source_name\":\"{}\","
					"\"projectile\":\"{:08X}\",\"power\":{},\"sneak\":{},\"bash\":{},\"blocked\":{},\"target_hp\":{:.2f},\"player_hp\":{:.2f},\"player_stamina\":{:.2f},\"player_magicka\":{:.2f},\"tracked\":{}",
					e->cause ? e->cause->GetFormID() : 0, e->cause ? Esc(e->cause->GetName()) : "", e->target ? e->target->GetFormID() : 0, e->target ? Esc(e->target->GetName()) : "",
					e->source, src ? Esc(src->GetName()) : "", e->projectile, fl.any(RE::TESHitEvent::Flag::kPowerAttack), fl.any(RE::TESHitEvent::Flag::kSneakAttack),
					fl.any(RE::TESHitEvent::Flag::kBashAttack), fl.any(RE::TESHitEvent::Flag::kHitBlocked), Av(tgt, RE::ActorValue::kHealth), Av(player, RE::ActorValue::kHealth),
					Av(player, RE::ActorValue::kStamina), Av(player, RE::ActorValue::kMagicka), g_target && tgt && tgt->GetFormID() == g_target));
				// geometry for the cone / block-arc fixtures (docs/re/COMBAT.md): both feet positions and body headings; for a hit on the player
				// the left shield node's -Z axis (what the engine's VR block test compares with the bearing to the attacker, +0x76E110)
				auto* ca = e->cause ? e->cause.get() : nullptr;
				auto* tr = e->target ? e->target.get() : nullptr;
				if (ca && tr) {
					std::string sh = "null";
					if (tr == player) {
						auto* vr = player->GetVRNodeData();
						if (auto* n = vr ? vr->LeftShieldOffsetNode.get() : nullptr) {
							sh = Vec(n->world.rotate * RE::NiPoint3{ 0.0f, 0.0f, -1.0f });
						}
					}
					Emit("hitgeo", std::format("\"cause\":\"{:08X}\",\"target\":\"{:08X}\",\"cpos\":{},\"tpos\":{},\"cyaw\":{:.4f},\"tyaw\":{:.4f},\"cscale\":{:.3f},\"tscale\":{:.3f},\"shield_negz\":{},\"blocked\":{}",
						ca->GetFormID(), tr->GetFormID(), Vec(ca->GetPosition()), Vec(tr->GetPosition()), ca->GetAngleZ(), tr->GetAngleZ(), ca->GetScale(), tr->GetScale(), sh,
						fl.any(RE::TESHitEvent::Flag::kHitBlocked)));
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};

		struct AnimSink : RE::BSTEventSink<RE::BSAnimationGraphEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::BSAnimationGraphEvent* e, RE::BSTEventSource<RE::BSAnimationGraphEvent>*) override
			{
				if (e && e->holder == RE::PlayerCharacter::GetSingleton()) {
					Emit("anim", std::format("\"tag\":\"{}\",\"payload\":\"{}\"", Esc(e->tag.c_str() ? e->tag.c_str() : ""), Esc(e->payload.c_str() ? e->payload.c_str() : "")));
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};

		// every magic effect applied to the player (a spell, a poison, a drink): who cast it and what it is. Found for the health that drained with no hit.
		struct MagicSink : RE::BSTEventSink<RE::TESMagicEffectApplyEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESMagicEffectApplyEvent* e, RE::BSTEventSource<RE::TESMagicEffectApplyEvent>*) override
			{
				auto* player = RE::PlayerCharacter::GetSingleton();
				if (e && e->target && e->target.get() == player) {
					auto* mg = RE::TESForm::LookupByID<RE::EffectSetting>(e->magicEffect);
					Emit("mgef", std::format("\"effect\":\"{:08X}\",\"name\":\"{}\",\"caster\":\"{:08X}\",\"caster_name\":\"{}\",\"hostile\":{},\"hp\":{:.2f}", e->magicEffect, mg ? Esc(mg->GetName()) : "",
						e->caster ? e->caster->GetFormID() : 0, e->caster ? Esc(e->caster->GetName()) : "", mg && mg->IsHostile(), Av(player, RE::ActorValue::kHealth)));
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};

		MagicSink g_magic;
		HitSink  g_hit;
		AnimSink g_anim;

		void Clear()
		{
			for (auto& r : g_spawned) {
				if (r && !r->IsDeleted()) {
					r->SetDelete(true);
				}
			}
			g_spawned.clear();
			g_target = 0;
			Emit("clear", "");
		}

		void RunOn(RE::TESObjectREFR* ref, const std::string& cmd)
		{
			auto* factory = shieldkin::FormFactoryByType(RE::FormType::Script);
			if (auto* script = factory ? static_cast<RE::Script*>(factory->Create()) : nullptr) {
				script->SetCommand(cmd);
				script->CompileAndRun(ref);
				delete script;
			}
		}

		void Spawn(RE::FormID a_base, float a_ahead, bool a_passive, const std::string& a_tag, bool a_real = false, bool a_body = false, bool a_keep = false,
			float a_angDeg = 0.0f, bool a_feet = false)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* vr = player ? player->GetVRNodeData() : nullptr;
			auto* hmd = vr ? vr->UprightHmdNode.get() : nullptr;
			auto* base = RE::TESForm::LookupByID<RE::TESNPC>(a_base);
			if (!player || !hmd || !base) {
				Emit("spawn", std::format("\"ok\":false,\"why\":\"{}\"", !base ? "no base" : "no player or head"));
				return;
			}
			auto ref = player->PlaceObjectAtMe(base, false);
			auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
			if (!actor) {
				Emit("spawn", "\"ok\":false,\"why\":\"place failed\"");
				return;
			}
			auto fwd = hmd->world.rotate * RE::NiPoint3{ 0.0f, 1.0f, 0.0f };
			fwd.z = 0.0f;
			const float pyaw = player->GetAngleZ();  // the body's heading (0 = +Y, clockwise): where the engine's own melee looks
			const RE::NiPoint3 bodyFwd{ std::sin(pyaw), std::cos(pyaw), 0.0f };
			if (a_body) {
				fwd = bodyFwd;
			}
			const float len = std::sqrt(fwd.x * fwd.x + fwd.y * fwd.y);
			if (len > 0.001f) {
				fwd.x /= len;
				fwd.y /= len;
			}
			if (a_angDeg != 0.0f) {  // ang=<deg>: the bearing off that forward, clockwise positive (the engine's heading convention)
				const float y = std::atan2(fwd.x, fwd.y) + a_angDeg * 0.017453292f;
				fwd = RE::NiPoint3{ std::sin(y), std::cos(y), 0.0f };
			}
			// feet: measured from the player's own position (what the engine's melee range and cone use), not the headset
			const RE::NiPoint3 org = a_feet ? player->GetPosition() : hmd->world.translate;
			const RE::NiPoint3 pos{ org.x + fwd.x * a_ahead, org.y + fwd.y * a_ahead, player->GetPositionZ() };
			actor->SetPosition(pos, true);
			// (facing back toward the player: the bearing of -fwd)
			actor->SetAngle(RE::NiPoint3{ 0.0f, 0.0f, std::atan2(-fwd.x, -fwd.y) });
			if (!a_keep) {  // keep: its own gear, health and AI (the brain's fights: a bandit that fights back)
				RunOn(actor, "removeallitems");
				if (!a_real) {  // real: its own health, for time-to-kill
					RunOn(actor, "forceav health 100000");
				}
				if (!a_passive) {  // an Iron Sword for the block trials; its AI wakes with "!fx attack"
					RunOn(actor, "additem 00012EB7 1");
					RunOn(actor, "equipitem 00012EB7");
				}
				RunOn(actor, "tai");  // no AI: it stands, takes hits, never fights back
			}
			g_spawned.emplace_back(ref);
			g_target = actor->GetFormID();
			g_wantPos = pos;
			g_wantUntil = a_keep ? 0.0 : Now() + 4.0;
			Emit("spawn", std::format("\"ang\":{:.1f},\"feet\":{},\"ppos\":{},\"pscale\":{:.3f},\"tscale\":{:.3f},", a_angDeg, a_feet, Vec(player->GetPosition()),
									  player->GetScale(), actor->GetScale()) +
						 std::format("\"pyaw\":{:.3f},\"bodyfwd\":{},\"body\":{},\"ok\":true,\"id\":\"{:08X}\",\"base\":\"{:08X}\",\"tag\":\"{}\",\"passive\":{},\"ahead\":{:.1f},\"pos\":{},\"head\":{},\"fwd\":{}",
							 pyaw, Vec(bodyFwd), a_body, actor->GetFormID(), a_base, Esc(a_tag), a_passive, a_ahead, Vec(pos), Vec(hmd->world.translate), Vec(fwd)));
		}

		// the strongest active effect of an archetype on an actor: its magnitude (0 when none)
		float ArchMag(RE::Actor* a, RE::EffectSetting::Archetype a_arch)
		{
			float best = 0.0f;
			auto* mt = a ? a->AsMagicTarget() : nullptr;
			if (mt) {
				mt->VisitActiveEffects([&](RE::ActiveEffect* ae) {
					auto* base = ae ? ae->GetBaseObject() : nullptr;
					if (base && base->GetArchetype() == a_arch) {
						best = (std::max)(best, ae->magnitude);
					}
					return RE::BSContainer::ForEachResult::kContinue;
				});
			}
			return best;
		}

		// every actor near the player (the summons count, the follow distance, a calmed bandit's state): `!fx actors [radius]`
		void Actors(float a_radius)
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			auto* pl = RE::ProcessLists::GetSingleton();
			if (!p || !pl) {
				return;
			}
			std::string list;
			int         n = 0;
			for (const auto& h : pl->highActorHandles) {
				auto a = h.get();
				if (!a || a.get() == p) {
					continue;
				}
				const float d = a->GetPosition().GetDistance(p->GetPosition());
				if (d > a_radius) {
					continue;
				}
				auto       cmd = a->GetCommandingActor();
				auto*      base = a->GetActorBase();
				const auto pos = a->GetPosition() - p->GetPosition();
				list += std::format("{}{{\"id\":\"{:08X}\",\"base\":\"{:08X}\",\"name\":\"{}\",\"dist\":{:.0f},\"dxy\":{:.0f},\"hp\":{:.1f},\"hpmax\":{:.1f},\"level\":{},\"dead\":{},\"disabled\":{},\"summoned\":{},"
									"\"by_player\":{},\"flag\":{},\"mine\":{},\"hostile\":{},\"combat\":{},\"scale\":{:.2f}}}",
					n ? "," : "", a->GetFormID(), base ? base->GetFormID() : 0u, Esc(a->GetName()), d, std::sqrt(pos.x * pos.x + pos.y * pos.y), Av(a.get(), RE::ActorValue::kHealth),
					a->GetActorValueMax(RE::ActorValue::kHealth), a->GetLevel(), a->IsDead(), a->IsDisabled(), a->IsSummoned(), a->IsSummonedByPlayer(), a->IsCommandedActor(), cmd && cmd.get() == p,
					a->IsHostileToActor(p), a->IsInCombat(), a->GetScale());
				++n;
			}
			Emit("actors", std::format("\"count\":{},\"radius\":{:.0f},\"list\":[{}]", n, a_radius, list));
		}

		// `!fx cast <spell hex> [self|player]`: the target actor casts a spell (at the player, or itself): the ward trials' hostile mage
		void NpcCast(RE::FormID a_spell, bool a_at_player)
		{
			auto* t = Target();
			auto* p = RE::PlayerCharacter::GetSingleton();
			auto* sp = RE::TESForm::LookupByID<RE::SpellItem>(a_spell);
			auto* c = t ? t->GetMagicCaster(RE::MagicSystem::CastingSource::kInstant) : nullptr;
			if (!t || !p || !sp || !c) {
				Emit("npccast", std::format("\"ok\":false,\"why\":\"{}\"", !t ? "no target" : !sp ? "no spell" : !c ? "no caster" : "no player"));
				return;
			}
			const float hp0 = Av(p, RE::ActorValue::kHealth), ward0 = Av(p, RE::ActorValue::kWardPower);
			c->CastSpellImmediate(sp, false, a_at_player ? static_cast<RE::TESObjectREFR*>(p) : t, 1.0f, false, 0.0f, t);
			Emit("npccast", std::format("\"ok\":true,\"spell\":\"{:08X}\",\"caster\":\"{:08X}\",\"at_player\":{},\"hp_before\":{:.2f},\"ward_before\":{:.2f}", a_spell, t->GetFormID(), a_at_player, hp0, ward0));
		}

		void Info()
		{
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (!p) {
				return;
			}
			std::string skills;
			for (auto [n, v] : { std::pair{ "OneHanded", RE::ActorValue::kOneHanded }, { "TwoHanded", RE::ActorValue::kTwoHanded }, { "Archery", RE::ActorValue::kArchery },
					 { "Block", RE::ActorValue::kBlock }, { "Destruction", RE::ActorValue::kDestruction }, { "HeavyArmor", RE::ActorValue::kHeavyArmor },
					 { "Health", RE::ActorValue::kHealth }, { "Stamina", RE::ActorValue::kStamina }, { "Magicka", RE::ActorValue::kMagicka },
					 { "DamageResist", RE::ActorValue::kDamageResist }, { "WeaponSpeedMult", RE::ActorValue::kWeaponSpeedMult }, { "LeftWeaponSpeedMultiply", RE::ActorValue::kLeftWeaponSpeedMultiply } }) {
				skills += std::format("{}\"{}\":{:.2f}", skills.empty() ? "" : ",", n, Av(p, v));
			}
			auto* vr = p->GetVRNodeData();
			Emit("info", std::format("\"right\":{},\"left\":{},\"skills\":{{{}}},\"right_wand\":{},\"left_wand\":{},\"hmd\":{},\"player\":{}", WeaponJson(p->GetEquippedObject(false)),
				WeaponJson(p->GetEquippedObject(true)), skills, vr ? NodePos(vr->RightWandNode.get()) : "null", vr ? NodePos(vr->LeftWandNode.get()) : "null",
				vr ? NodePos(vr->UprightHmdNode.get()) : "null", Vec(p->GetPosition())));
		}
	}

	void Log(const char* a_kind, const std::string& a_body)
	{
		Emit(a_kind, a_body);
	}

	void Install()
	{
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESHitEvent>(&g_hit);
			src->AddEventSink<RE::TESMagicEffectApplyEvent>(&g_magic);
		}
		logger::info("combatfx: hit sink installed");
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!fx", 0) != 0) {
			return false;
		}
		std::istringstream in(a_cmd.substr(3));
		std::string        verb;
		in >> verb;
		if (verb == "on") {
			std::string name;
			std::getline(in >> std::ws, name);
			if (!g_animSink) {
				if (auto* p = RE::PlayerCharacter::GetSingleton()) {
					g_animSink = p->AddAnimationGraphEventSink(&g_anim);
					logger::info("combatfx: animation sink {}", g_animSink ? "added" : "refused");
				}
			}
			g_trial = true;
			g_trialName = name;
			Emit("mark", std::format("\"text\":\"trial on {}\",\"anim_sink\":{}", Esc(name), g_animSink));
		} else if (verb == "off") {
			g_trial = false;
			Emit("mark", "\"text\":\"trial off\"");
		} else if (verb == "mark") {
			std::string text;
			std::getline(in >> std::ws, text);
			Emit("mark", std::format("\"text\":\"{}\"", Esc(text)));
		} else if (verb == "spawn") {
			std::string hex, mode = "passive", tag, flag;
			float       ahead = 80.0f;
			bool        real = false, body = false, keep = false, feet = false;
			float       ang = 0.0f;
			in >> hex >> ahead >> mode >> tag;
			while (in >> flag) {
				real |= flag == "real";
				body |= flag == "body";
				keep |= flag == "keep";
				feet |= flag == "feet";
				if (flag.rfind("ang=", 0) == 0) {
					ang = std::strtof(flag.c_str() + 4, nullptr);
				}
			}
			Spawn(static_cast<RE::FormID>(std::strtoul(hex.c_str(), nullptr, 16)), ahead, mode != "hostile", tag, real, body, keep, ang, feet);
		} else if (verb == "clear") {
			Clear();
		} else if (verb == "info") {
			Info();
		} else if (verb == "draw" || verb == "sheathe") {
			if (auto* p = RE::PlayerCharacter::GetSingleton()) {
				p->DrawWeaponMagicHands(verb == "draw");
				Emit("mark", std::format("\"text\":\"{}\",\"weapon_state\":{}", verb, static_cast<int>(p->AsActorState()->GetWeaponState())));
			}
		} else if (verb == "attack") {  // the target fights the player (the block trials)
			auto* t = Target();
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (t && p) {
				RunOn(t, "tai");  // toggles the AI back on if it was off
				t->StartCombat(p);
				Emit("mark", std::format("\"text\":\"target {:08X} attacks\"", t->GetFormID()));
			}
		} else if (verb == "hazards" || verb == "clearhazards") {  // log (and with "clearhazards" delete) the hazards (fire from spells ...) within 2500 of the player
			auto* p = RE::PlayerCharacter::GetSingleton();
			int   n = 0;
			std::string list;
			if (auto* cell = p ? p->GetParentCell() : nullptr) {
				cell->ForEachReferenceInRange(p->GetPosition(), 2500.0f, [&](RE::TESObjectREFR* r) {
					if (r && r->GetFormType() == RE::FormType::PlacedHazard && !r->IsDeleted() && !r->IsDisabled()) {
						if (n < 12) {
							list += std::format("{}{{\"id\":\"{:08X}\",\"base\":\"{}\",\"d\":{:.0f}}}", n ? "," : "", r->GetFormID(), r->GetBaseObject() ? Esc(r->GetBaseObject()->GetName()) : "", r->GetPosition().GetDistance(p->GetPosition()));
						}
						++n;
						if (verb == "clearhazards") {
							r->SetDelete(true);
						}
					}
					return RE::BSContainer::ForEachResult::kContinue;
				});
			}
			Emit("hazards", std::format("\"n\":{},\"cleared\":{},\"list\":[{}]", n, verb == "clearhazards", list));
		} else if (verb == "radius" && !REL::Module::IsVR()) {
			Emit("radius", "\"refused\":\"not VR\"");  // (+0x5E9910 is SkyrimVR 1.4.15's, SE 36447: docs/design/flat-players.md)
		} else if (verb == "radius") {  // the engine's melee radius (+0x5E9910, the bound's max y x scale) of the target and the player (docs/re/COMBAT.md)
			static const REL::Relocation<float (*)(RE::Actor*)> radius{ REL::Offset(0x5E9910) };
			auto one = [&](RE::Actor* a) {
				if (!a) {
					return std::string("null");
				}
				return std::format("{{\"id\":\"{:08X}\",\"name\":\"{}\",\"radius\":{:.3f},\"scale\":{:.3f},\"bmin\":{},\"bmax\":{}}}", a->GetFormID(), Esc(a->GetName()),
					radius(a), a->GetScale(), Vec(a->GetBoundMin()), Vec(a->GetBoundMax()));
			};
			Emit("radius", std::format("\"target\":{},\"player\":{}", one(Target()), one(RE::PlayerCharacter::GetSingleton())));
		} else if (verb == "trun") {  // "!fx trun <console command>": run a console command on the target (forceav speedmult 0, tai ...)
			std::string cmd;
			std::getline(in >> std::ws, cmd);
			if (auto* t = Target()) {
				RunOn(t, cmd);
				Emit("mark", std::format("\"text\":\"trun {:08X} {}\"", t->GetFormID(), Esc(cmd)));
			}
		} else if (verb == "actors") {
			float radius = 3000.0f;
			in >> radius;
			Actors(radius);
		} else if (verb == "cast") {
			std::string hex, at;
			in >> hex >> at;
			NpcCast(static_cast<RE::FormID>(std::strtoul(hex.c_str(), nullptr, 16)), at != "self");
		} else if (verb == "fight") {  // the target (spawned with "keep": its own AI on) starts combat with the player
			auto* t = Target();
			auto* p = RE::PlayerCharacter::GetSingleton();
			if (t && p) {
				t->StartCombat(p);
				Emit("mark", std::format("\"text\":\"target {:08X} fights\"", t->GetFormID()));
			}
		} else if (verb == "anim") {  // PC-style actions: a graph event the engine's own attack/block/bow/spell input would send
			std::string ev;
			in >> ev;
			if (auto* p = RE::PlayerCharacter::GetSingleton()) {
				const bool ok = p->NotifyAnimationGraph(ev);
				Emit("act", std::format("\"event\":\"{}\",\"ok\":{},\"stamina\":{:.2f},\"magicka\":{:.2f}", Esc(ev), ok, Av(p, RE::ActorValue::kStamina), Av(p, RE::ActorValue::kMagicka)));
			}
		} else if (verb == "var") {  // "!fx var <name> <int|float|bool> <value>": an animation graph variable
			std::string name, type;
			float       v = 0;
			in >> name >> type >> v;
			if (auto* p = RE::PlayerCharacter::GetSingleton()) {
				bool ok = type == "bool" ? p->SetGraphVariableBool(name, v != 0) : type == "int" ? p->SetGraphVariableInt(name, static_cast<int>(v)) : p->SetGraphVariableFloat(name, v);
				Emit("act", std::format("\"var\":\"{}\",\"ok\":{}", Esc(name), ok));
			}
		} else if (verb == "heal") {
			if (auto* p = RE::PlayerCharacter::GetSingleton()) {
				for (const char* c : { "restoreav health 100000", "restoreav stamina 100000", "restoreav magicka 100000" }) {
					RunOn(p, c);
				}
			}
			if (auto* t = Target()) {
				RunOn(t, "restoreav health 100000");
			}
		}
		return true;
	}

	void Update(float)
	{
		if (g_wantUntil > Now()) {
			if (auto* t = Target(); t && t->GetPosition().GetDistance(g_wantPos) > 6.0f) {
				t->SetPosition(g_wantPos, true);
			}
		}
		if (!g_trial) {
			return;
		}
		auto* p = RE::PlayerCharacter::GetSingleton();
		auto* vr = p ? p->GetVRNodeData() : nullptr;
		if (!p || !vr) {
			return;
		}
		RE::NiAVObject* weapon = nullptr;
		RE::NiAVObject* shield = nullptr;
		if (auto* root = p->Get3D(true)) {
			weapon = root->GetObjectByName("WEAPON");
			shield = root->GetObjectByName("SHIELD");
		}
		auto* t = Target();
		std::string wb = "null";
		if (weapon) {  // the weapon's bounding sphere: its centre is mid-blade, so (centre - node) points along the blade
			const auto c = weapon->worldBound.center;
			const auto r = weapon->world.rotate;
			wb = std::format("[{:.1f},{:.1f},{:.1f},{:.1f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f}]", c.x, c.y, c.z, weapon->worldBound.radius,
				r.entry[0][0], r.entry[1][0], r.entry[2][0], r.entry[0][1], r.entry[1][1], r.entry[2][1], r.entry[0][2], r.entry[1][2], r.entry[2][2]);
		}
		std::string sh = "null";
		if (shield) {
			const auto c = shield->worldBound.center;
			const auto r = shield->world.rotate;
			const auto q = shield->world.translate;
			sh = std::format("[{:.1f},{:.1f},{:.1f},{:.1f},{:.1f},{:.1f},{:.1f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f},{:.2f}]", q.x, q.y, q.z, c.x, c.y, c.z, shield->worldBound.radius,
				r.entry[0][0], r.entry[1][0], r.entry[2][0], r.entry[0][1], r.entry[1][1], r.entry[2][1], r.entry[0][2], r.entry[1][2], r.entry[2][2]);
		}
		Emit("frame", std::format("\"sh\":{},\"ao\":{},\"ad\":{},\"so\":{},\"sd\":{},\"wb\":{},\"rw\":{},\"lw\":{},\"hmd\":{},\"wpn\":{},\"rhnd\":{},\"thp\":{:.2f},\"hp\":{:.2f},\"st\":{:.2f},\"mg\":{:.2f},\"atk\":{},\"blk\":{},\"wst\":{},\"tpos\":{}",
			sh, NodePos(vr->ArrowOrigin.get()), NodePos(vr->ArrowDestination.get()), NodePos(vr->SpellOrigin.get()), NodePos(vr->SpellDestination.get()), wb, NodePos(vr->RightWandNode.get()), NodePos(vr->LeftWandNode.get()), NodePos(vr->UprightHmdNode.get()), NodePos(weapon), NodePos(vr->NPCRHnd.get()),
			Av(t, RE::ActorValue::kHealth), Av(p, RE::ActorValue::kHealth), Av(p, RE::ActorValue::kStamina), Av(p, RE::ActorValue::kMagicka),
			static_cast<int>(p->AsActorState()->GetAttackState()), p->IsBlocking(), static_cast<int>(p->AsActorState()->GetWeaponState()), t ? Vec(t->GetPosition()) : "null")
			// (the magic fixture's facts, additive: the player's ward, armour, regeneration inputs and combat flag; the target's stamina, magicka, speed, level, resists, calm / fear, combat flag, attack state)
			+ std::format(",\"ward\":{:.2f},\"dr\":{:.2f},\"mrate\":{:.3f},\"mrm\":{:.3f},\"mmax\":{:.2f},\"pcombat\":{},\"tst\":{:.2f},\"tmg\":{:.2f},\"tspd\":{:.2f},\"tlvl\":{},\"tfrost\":{:.1f},\"tshock\":{:.1f},\"tcalm\":{:.1f},\"tfear\":{:.1f},"
						  "\"tcombat\":{},\"tatk\":{},\"tdead\":{},\"tagg\":{:.1f},\"tstmax\":{:.1f},\"tmgmax\":{:.1f}",
				Av(p, RE::ActorValue::kWardPower), Av(p, RE::ActorValue::kDamageResist), Av(p, RE::ActorValue::kMagickaRate), Av(p, RE::ActorValue::kMagickaRateMult), p->GetActorValueMax(RE::ActorValue::kMagicka),
				p->IsInCombat(), Av(t, RE::ActorValue::kStamina), Av(t, RE::ActorValue::kMagicka), Av(t, RE::ActorValue::kSpeedMult), t ? t->GetLevel() : 0, Av(t, RE::ActorValue::kResistFrost),
				Av(t, RE::ActorValue::kResistShock), ArchMag(t, RE::EffectSetting::Archetype::kCalm), ArchMag(t, RE::EffectSetting::Archetype::kDemoralize), t && t->IsInCombat(),
				t ? static_cast<int>(t->AsActorState()->GetAttackState()) : -1, t && t->IsDead(), Av(t, RE::ActorValue::kAggression), t ? t->GetActorValueMax(RE::ActorValue::kStamina) : -1.0f,
				t ? t->GetActorValueMax(RE::ActorValue::kMagicka) : -1.0f));
	}
}
