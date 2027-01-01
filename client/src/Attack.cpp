#include "Attack.h"
#include "CombatFx.h"
#include "Vote.h"
#include "Gates.h"
#include "Npcs.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstdlib>
#include <format>
#include <map>
#include <optional>
#include <sstream>

namespace shieldkin::attack
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		const Clock::time_point g_t0 = Clock::now();
		double Now() { return std::chrono::duration<double>(Clock::now() - g_t0).count(); }

		// SkyrimVR.exe 1.4.15 (docs/sim/COMBAT-PARITY.md, "How the addresses were found"):
		//   +0x6307D0  SE 37650  void DoMeleeHitFrame(Actor*, bool a_leftHand, bool a_hit)  (HitFrameHandler's work: stamina, target cast, hit)
		//   +0x2465B0  SE 17693  void TESObjectWEAP::Fire(TESObjectWEAP*, TESObjectREFR* source, TESAmmo*, EnchantmentItem*, AlchemyItem*)
		using MeleeHit_t = void (*)(RE::Actor*, bool, bool);
		using Fire_t = void (*)(RE::TESObjectWEAP*, RE::TESObjectREFR*, RE::TESAmmo*, RE::EnchantmentItem*, RE::AlchemyItem*);
		//   +0x16F5428 ArrowReleaseHandler vtable (slot 1 = its handler, +0x74CA60: the bow's arrowRelease -> TESObjectWEAP::Fire). For
		//   the VR player Fire launches from the VR node ArrowFireNode (VR_NODE_DATA +0x5E8) along that node's rotation, which only a
		//   hand-nocked arrow places; the hook puts it at the head, aimed at the bot's target (or along the head's forward)
		using Handler_t = std::uint64_t (*)(void*, RE::Actor*, void*);
		Handler_t g_arrowOrig = nullptr;
		RE::FormID g_aim = 0;   // the target the bot shoots at (its torso); 0 = along the head's forward
		int        g_aimAxis = 1;  // which local axis of ArrowFireNode is the arrow's direction (0 x, 1 y, 2 z)
		float      g_aimPitch = 0.0f;  // degrees down from the head's forward when there is no aim target (a summon needs the ground in its aim)

		bool        g_on = false;
		// the last `!atk arm`'s answer, for the fight file (drv.arm): the pilot reads it and says it in the bot's log (mq-run round 78: the
		// answer lived only in the shared combatfx file, which no run kept, so a fist fight with a sword in the pack went unexplained)
		std::string g_armAns = "none asked";
		int         g_armN = 0;
		bool        g_sink = false;
		double      g_sinkAt = -100.0;
		int         g_pendingHit = 0;  // 1 right, 2 left: the player's HitFrame came; the hit runs on the next frame
		bool        g_lastLeft = false;
		bool        g_blocking = false;
		double      g_blockUntil = 0.0, g_looseAt = 0.0, g_releaseAt[2]{ 0.0, 0.0 };
		double      g_drawAt = 0.0;  // when the bot's bow draw began (its PC draw time, for the arrow's power)
		std::uint64_t g_hits = 0;

		// What the driver did last, for the combat senses (Fight.cpp): per hand the kind of the last command (1 light, 2 power, 3 bash,
		// 5 bow draw, 6 spell), when it was sent, and whether the graph has said the hand is free again (AttackWinStart) or stopped (attackStop)
		struct Hand
		{
			int    kind = 0;
			double t0 = -100.0;
			bool   power = false, free = false, stop = false;
		};
		Hand   g_hand[2];
		bool   g_bowHeld = false;     // a bow draw is on (until loose)
		int    g_slot = 0;            // the loadout in use (0 = A, 1 = B)
		double g_blockSince = 0.0;
		double g_busyUntil = 0.0;     // an equip or a drink under way
		int    g_busyKind = 0;        // 1 equip, 2 drink
		struct Loadout
		{
			RE::FormID r = 0, l = 0;
			bool       set = false;
		};
		Loadout g_load[2];
		void Mark(int a_hand, int a_kind, bool a_power)
		{
			g_hand[a_hand] = Hand{ a_kind, Now(), a_power, false, false };
		}

		RE::PlayerCharacter* P() { return RE::PlayerCharacter::GetSingleton(); }

		float Av(RE::Actor* a, RE::ActorValue v) { return a ? a->AsActorValueOwner()->GetActorValue(v) : -1.0f; }

		std::string State(RE::Actor* p)
		{
			if (!p) {
				return "\"player\":null";
			}
			return std::format("\"stamina\":{:.2f},\"magicka\":{:.2f},\"health\":{:.2f},\"atk_state\":{},\"blocking\":{},\"wst\":{},\"ward\":{:.2f}", Av(p, RE::ActorValue::kStamina),
				Av(p, RE::ActorValue::kMagicka), Av(p, RE::ActorValue::kHealth), static_cast<int>(p->AsActorState()->GetAttackState()), p->IsBlocking(),
				static_cast<int>(p->AsActorState()->GetWeaponState()), Av(p, RE::ActorValue::kWardPower));
		}

		void Log(const std::string& a_body) { combatfx::Log("atk", a_body); }

		std::string V3(const RE::NiPoint3& v) { return std::format("[{:.1f},{:.1f},{:.1f}]", v.x, v.y, v.z); }

		int AmmoCount(RE::Actor* p)
		{
			auto* ammo = p ? p->GetCurrentAmmo() : nullptr;
			if (!ammo) {
				return -1;
			}
			auto inv = p->GetInventoryCounts();
			auto it = inv.find(ammo);
			return it == inv.end() ? 0 : it->second;
		}

		RE::NiAVObject* HeadNode(RE::PlayerCharacter* p)
		{
			auto* vr = p ? p->GetVRNodeData() : nullptr;
			if (!vr) {
				return nullptr;
			}
			return vr->HmdNode ? static_cast<RE::NiAVObject*>(vr->HmdNode.get()) : static_cast<RE::NiAVObject*>(vr->UprightHmdNode.get());
		}

		// where a bot's shot leaves from and goes: from just ahead of the head toward the aim target's chest (or the head's forward)
		bool AimRay(RE::PlayerCharacter* p, RE::NiPoint3& a_from, RE::NiPoint3& a_dir)
		{
			auto* head = HeadNode(p);
			if (!head) {
				return false;
			}
			const auto  hp = head->world.translate;
			RE::NiPoint3 dir = head->world.rotate * RE::NiPoint3{ 0.0f, 1.0f, 0.0f };
			if (g_aimPitch != 0.0f && !g_aim) {
				const float hl = std::sqrt(dir.x * dir.x + dir.y * dir.y);
				const float pr = g_aimPitch * 0.017453292f;
				if (hl > 0.001f) {
					dir = RE::NiPoint3{ dir.x / hl * std::cos(pr), dir.y / hl * std::cos(pr), -std::sin(pr) };
				}
			}
			if (auto* t = g_aim ? RE::TESForm::LookupByID<RE::TESObjectREFR>(g_aim) : nullptr) {
				auto  tp = t->GetPosition();
				auto* a = t->As<RE::Actor>();
				tp.z += a ? a->GetHeight() * 0.7f : 0.0f;
				dir = tp - hp;
			}
			const float len = dir.Length();
			if (len < 0.001f) {
				return false;
			}
			dir = dir / len;
			a_from = hp + dir * 40.0f;
			a_dir = dir;
			return true;
		}

		// a rotation whose chosen local axis (g_aimAxis) is a_fwd, level (x right, y forward, z up when the axis is y)
		RE::NiMatrix3 AimMatrix(const RE::NiPoint3& a_fwd, int a_axis)
		{
			RE::NiPoint3 up{ 0.0f, 0.0f, 1.0f };
			RE::NiPoint3 right = a_fwd.Cross(up);
			if (right.Length() < 0.001f) {
				right = { 1.0f, 0.0f, 0.0f };
			}
			right.Unitize();
			const RE::NiPoint3 up2 = right.Cross(a_fwd);
			// (right-handed in each case: x right, y forward, z up; x forward, y left, z up; x right, y down, z forward)
			const RE::NiPoint3 cols[3] = { a_axis == 0 ? a_fwd : right, a_axis == 1 ? a_fwd : (a_axis == 0 ? right * -1.0f : up2 * -1.0f), a_axis == 2 ? a_fwd : up2 };
			RE::NiMatrix3 m;
			for (int c = 0; c < 3; ++c) {
				m.entry[0][c] = cols[c].x;
				m.entry[1][c] = cols[c].y;
				m.entry[2][c] = cols[c].z;
			}
			return m;
		}

		bool AimNode(RE::PlayerCharacter* p, RE::NiAVObject* a_node, int a_axis)
		{
			RE::NiPoint3 from, fwd;
			if (!a_node || !AimRay(p, from, fwd)) {
				return false;
			}
			a_node->world.rotate = AimMatrix(fwd, a_axis);
			a_node->world.translate = from;
			return true;
		}

		void AimArrowNode(RE::PlayerCharacter* p)
		{
			auto* vr = p ? p->GetVRNodeData() : nullptr;
			AimNode(p, vr ? vr->ArrowFireNode.get() : nullptr, g_aimAxis);
		}

		// SkyrimVR.exe+0x1E717A8: the bow-aim mode TESObjectWEAP::Fire reads (set: from ArrowFireNode's pose; clear: from the
		// HMD node's forward, steered toward CrosshairParent within a cone)
		bool BowNodeMode() { return *REL::Relocation<std::uint8_t*>{ REL::Offset(0x1E717A8) }.get() != 0; }

		// while the engine fires for the bot: the HMD's rotation and the crosshair put on the aim too (restored after)
		struct HeadOverride
		{
			RE::NiAVObject* hmd = nullptr;
			RE::NiAVObject* cross = nullptr;
			RE::NiTransform hmdW{}, crossW{};
			explicit HeadOverride(RE::PlayerCharacter* p)
			{
				auto* vr = p ? p->GetVRNodeData() : nullptr;
				RE::NiPoint3 from, fwd;
				if (!vr || !AimRay(p, from, fwd)) {
					return;
				}
				hmd = vr->HmdNode.get();
				cross = vr->CrosshairParent.get();
				if (hmd) {
					hmdW = hmd->world;
					hmd->world.rotate = AimMatrix(fwd, 1);
				}
				if (cross) {
					crossW = cross->world;
					cross->world.translate = from + fwd * 2000.0f;
				}
			}
			~HeadOverride()
			{
				if (hmd) {
					hmd->world = hmdW;
				}
				if (cross) {
					cross->world = crossW;
				}
			}
		};

		// (r1011, [Experimental] AiShows) whether this actor's own shot is not this game's to launch: the server runs it and shows its arrow or
		// bolt. Asked of the actor: a character the server made at run time too (PuppetServerMade), whose own shot flew beside the server's.
		bool ServersShot(RE::Actor* a_actor, const char* a_what)
		{
			if (!gates::Get().aiShows || !npcs::IsServerDriven(a_actor)) {
				return false;
			}
			static std::atomic<std::uint32_t> s_logged{ 0 };
			if ((a_actor->GetFormID() >> 24) == 0xFF && s_logged.fetch_add(1, std::memory_order_relaxed) < 40) {
				logger::info("ai-show: the own {} of {:08X} '{}', this game's copy of the server's {:08X}, launches nothing: the server shows it (PuppetServerMade)", a_what,
					a_actor->GetFormID(), a_actor->GetName(), npcs::ListId(a_actor));
			}
			return true;
		}

		std::uint64_t ArrowThunk(void* a_self, RE::Actor* a_actor, void* a_arg)
		{
			auto* p = P();
			// (r871, [Experimental] AiShows) a server-driven NPC's own arrowRelease launches nothing: its arrow is the server's show
			// (Quests.cpp ShowAi), so every screen draws exactly one
			if (a_actor && a_actor != p && ServersShot(a_actor, "arrow")) {
				return 0;
			}
			const bool mine = g_on && a_actor && a_actor == p;
			const int  n0 = mine ? AmmoCount(p) : 0;
			std::optional<HeadOverride> head;
			auto* vrd = mine ? p->GetVRNodeData() : nullptr;
			float drawWas = 0.0f, power = 0.0f;
			const double held = Now() - g_drawAt;
			if (mine) {
				AimArrowNode(p);
				head.emplace(p);
				// Projectile::Launch gives the VR player's arrow max(the VR string's draw, the PC draw-time power): a PC-style
				// draw never pulls the VR string, so its draw is set to the PC curve of the time held (SkyrimVR.exe+0x3CE8A0,
				// fArrowBowMinTime .. full draw over the bow's speed: what Launch computes for a flat-Skyrim PC)
				static const REL::Relocation<float (*)(float, float)> curve{ REL::Offset(0x3CE8A0) };
				auto* eq = p->GetEquippedObject(false);
				auto* w = eq ? eq->As<RE::TESObjectWEAP>() : nullptr;
				power = curve(static_cast<float>(held), w ? w->GetSpeed() : 1.0f);
				if (vrd) {
					drawWas = vrd->currentBowDrawAmount;
					vrd->currentBowDrawAmount = power;
				}
			}
			const auto r = g_arrowOrig(a_self, a_actor, a_arg);
			head.reset();
			if (vrd) {
				vrd->currentBowDrawAmount = drawWas;
			}
			if (mine) {
				RE::NiPoint3 from, dir;
				AimRay(p, from, dir);
				Log(std::format("\"op\":\"arrow_release\",\"ammo_before\":{},\"ammo_after\":{},\"from\":{},\"dir\":{},\"aim\":\"{:08X}\",\"node_mode\":{},\"held\":{:.2f},\"power\":{:.3f},\"vr_draw_was\":{:.3f},{}", n0, AmmoCount(p), V3(from), V3(dir), g_aim, BowNodeMode(), held, power, drawWas, State(p)));
			}
			return r;
		}

		RE::MagicCaster* Caster(RE::Actor* p, bool a_left)
		{
			return p ? p->GetMagicCaster(a_left ? RE::MagicSystem::CastingSource::kLeftHand : RE::MagicSystem::CastingSource::kRightHand) : nullptr;
		}

		// a bot's spell leaves from ahead of its head toward its aim: the caster's magic node (and the hand's VR spell nodes)
		std::string AimCaster(RE::PlayerCharacter* p, bool a_left)
		{
			auto*        c = Caster(p, a_left);
			auto*        node = c ? c->GetMagicNode() : nullptr;
			const auto   before = node ? V3(node->world.translate) : std::string("null");
			AimNode(p, node, g_aimAxis);
			if (auto* vr = p ? p->GetVRNodeData() : nullptr) {
				AimNode(p, a_left ? vr->SecondaryMagicAimNode.get() : vr->SpellOrigin.get(), g_aimAxis);
			}
			return before;
		}

		bool g_casting[2]{ false, false };  // the bot's hand is casting: its magic node is aimed every frame

		Handler_t g_spellOrig[2]{ nullptr, nullptr };
		template <int H>
		std::uint64_t SpellFireThunk(void* a_self, RE::Actor* a_actor, void* a_arg)
		{
			auto* p = P();
			// (r891, [Experimental] AiShows) a server-driven NPC's own SpellFire (its cast animation's clip event, which the server's cast
			// show plays) casts nothing: its bolt is the server's show (Quests.cpp ShowAi) and its hit the server's, as ArrowThunk's arrow
			if (a_actor && a_actor != p && ServersShot(a_actor, "spell")) {
				return 0;
			}
			const bool mine = g_on && a_actor && a_actor == p;
			std::string node;
			std::optional<HeadOverride> head;
			const float mg = mine ? Av(p, RE::ActorValue::kMagicka) : 0.0f;
			if (mine) {
				node = AimCaster(p, H == 1);
				head.emplace(p);
			}
			const auto r = g_spellOrig[H](a_self, a_actor, a_arg);
			head.reset();
			if (mine) {
				Log(std::format("\"op\":\"spell_fire\",\"left\":{},\"magic_node_was\":{},\"magicka_before\":{:.2f},\"aim\":\"{:08X}\",{}", H == 1, node, mg, g_aim, State(p)));
			}
			return r;
		}

		void InstallArrowHook()
		{
			if (g_arrowOrig) {
				return;
			}
			REL::Relocation<std::uintptr_t> vt{ REL::Offset(0x16F5428) };
			g_arrowOrig = reinterpret_cast<Handler_t>(vt.write_vfunc(1, reinterpret_cast<std::uintptr_t>(&ArrowThunk)));
			// RightHandSpellFireHandler (+0x16F5038) and LeftHandSpellFireHandler (+0x16F5020): MRh/MLh_SpellFire_Event -> the caster's cast
			REL::Relocation<std::uintptr_t> vr{ REL::Offset(0x16F5038) }, vl{ REL::Offset(0x16F5020) };
			g_spellOrig[0] = reinterpret_cast<Handler_t>(vr.write_vfunc(1, reinterpret_cast<std::uintptr_t>(&SpellFireThunk<0>)));
			g_spellOrig[1] = reinterpret_cast<Handler_t>(vl.write_vfunc(1, reinterpret_cast<std::uintptr_t>(&SpellFireThunk<1>)));
			logger::info("attack: arrowRelease and spell fire hooks installed");
		}

		// the caster's own steps (SkyrimVR.exe): +0x553BB0 start charging (RightHandSpellCastHandler's call: state 2 and
		// StartChargeImpl; MagicCaster::UpdateImpl then counts the spell's charge time to ready); +0x550B20 cast (the
		// SpellFire handlers' call: CheckCast, FindTargets, SpellCast, magicka); +0x550D40 InterruptCast(refund)
		void StartCharge(RE::MagicCaster* c)
		{
			static const REL::Relocation<void (*)(RE::MagicCaster*)> fn{ REL::Offset(0x553BB0) };
			fn(c);
		}
		bool CastNow(RE::MagicCaster* c)
		{
			static const REL::Relocation<bool (*)(RE::MagicCaster*, void*, bool)> fn{ REL::Offset(0x550B20) };
			return fn(c, nullptr, true);
		}
		void Interrupt(RE::MagicCaster* c)
		{
			static const REL::Relocation<void (*)(RE::MagicCaster*, bool)> fn{ REL::Offset(0x550D40) };
			fn(c, false);
		}

		// Dual casting (SkyrimVR.exe 1.4.15, decompiled): the PC's dual cast is a flag on the actor's process (+0x45F of the high process data,
		// Actor::SetWantDualCasting +0x63AED0, SE 37814) that the engine's request step (+0x550540) copies into the caster
		// (ActorMagicCaster vfunc 0xB8 = SetDualCasting) and, when set, charges cost = DualCost(cost) (+0x3D0FA0 =
		// fMagicDualCastingCostMult x cost); the cast step (+0x550B20) and SpellCast then read the caster's flag (effects with MGEF flag
		// 0x200000 get fMagicDualCastingEffectivenessBase, +0x540820). The flag is set from the test +0x63AF50 (SE 37816): both hands'
		// casters idle, the same spell in both hands, spell type 0, and for the player the perk entry point 0x4B "Can Dual Cast Spell".
		// The driver skips the request step, so it makes the same calls itself.
		using SetWantDual_t = void (*)(RE::Actor*, bool);
		using DualTest_t = std::uint64_t (*)(RE::Actor*);
		using DualCost_t = float (*)(void*, float);
		bool g_dual = false;    // a dual cast is held (`cast both`)
		bool g_dualOk = false;  // the engine's dual test (+0x63AF50) when the cast began: it needs both hands' casters without a current spell, so it is asked before they are primed

		bool DualWanted(RE::Actor* p)  // the process flag the engine's request step reads (+0x45F of the process' high data)
		{
			auto* proc = p ? *reinterpret_cast<std::uintptr_t**>(reinterpret_cast<std::uintptr_t>(p) + 0xF0) : nullptr;
			auto* high = proc ? reinterpret_cast<std::uint8_t*>(proc[2]) : nullptr;  // (+0x10)
			return high && high[0x45F] != 0;
		}

		struct DualInfo
		{
			bool  test = false, retest = false;
			float base = 0.0f, cost = 0.0f;
		};

		// the engine's dual test, the flag on the actor and on both casters, and the cost the caster is charged (currentSpellCost, as +0x550540)
		DualInfo DualPrepare(RE::PlayerCharacter* p, RE::MagicCaster* a_right)
		{
			static const REL::Relocation<DualTest_t>    test{ REL::Offset(0x63AF50) };
			static const REL::Relocation<SetWantDual_t> want{ REL::Offset(0x63AED0) };
			static const REL::Relocation<DualCost_t>    dcost{ REL::Offset(0x3D0FA0) };
			DualInfo d;
			d.retest = (test(p) & 0xFF) != 0;  // (false once the casters hold the spell: logged, not used)
			d.test = g_dualOk;
			want(p, d.test);
			for (bool left : { false, true }) {
				if (auto* c = Caster(p, left)) {
					c->SetDualCasting(d.test);
				}
			}
			auto* sp = a_right ? a_right->currentSpell : nullptr;
			d.base = sp ? sp->CalculateMagickaCost(p) : 0.0f;
			d.cost = d.test ? dcost(p->AsActorValueOwner(), d.base) : d.base;
			if (a_right) {
				a_right->currentSpellCost = d.cost;
			}
			return d;
		}

		void DualReset(RE::PlayerCharacter* p)
		{
			static const REL::Relocation<SetWantDual_t> want{ REL::Offset(0x63AED0) };
			g_dualOk = false;
			want(p, false);
			for (bool left : { false, true }) {
				if (auto* c = Caster(p, left)) {
					c->SetDualCasting(false);
				}
			}
		}

		bool IsConcentration(RE::MagicItem* a_spell)
		{
			return a_spell && a_spell->GetCastingType() == RE::MagicSystem::CastingType::kConcentration;
		}

		int    g_lastState[2]{ -1, -1 };
		float  g_charge[2]{ 0.0f, 0.0f };  // the spell's charge time (the caster's own, as SetCurrentSpell set it)
		double g_castAt[2]{ 0.0, 0.0 };
		bool g_concentrating[2]{ false, false };

		// the hand's caster takes the equipped spell (VR leaves it unset until a VR hand readies it)
		void PrimeCaster(RE::PlayerCharacter* p, bool a_left)
		{
			auto* c = Caster(p, a_left);
			auto* eq = p ? p->GetEquippedObject(a_left) : nullptr;
			auto* sp = eq ? eq->As<RE::SpellItem>() : nullptr;  // (As<MagicItem> is null: MagicItem has no form type)
			if (c && sp && c->currentSpell != sp) {
				c->SetCurrentSpell(sp);
			}
			static RE::FormID s_logged[2]{ 0, 0 };
			if (s_logged[a_left ? 1 : 0] == (c && c->currentSpell ? c->currentSpell->GetFormID() : 0)) {
				return;
			}
			s_logged[a_left ? 1 : 0] = c && c->currentSpell ? c->currentSpell->GetFormID() : 0;
			Log(std::format("\"op\":\"prime\",\"left\":{},\"caster\":{},\"equipped\":\"{:08X}\",\"spell\":\"{:08X}\",\"current\":\"{:08X}\"", a_left, c != nullptr,
				eq ? eq->GetFormID() : 0, sp ? sp->GetFormID() : 0, c && c->currentSpell ? c->currentSpell->GetFormID() : 0));
		}

		struct AnimSink : RE::BSTEventSink<RE::BSAnimationGraphEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::BSAnimationGraphEvent* e, RE::BSTEventSource<RE::BSAnimationGraphEvent>*) override
			{
				if (g_on && e && e->holder == P() && e->tag == "HitFrame") {
					// the payload names the hand on a left-hand swing (dual wield); else the hand of the last intent
					const std::string pl = e->payload.c_str() ? e->payload.c_str() : "";
					const bool left = pl.find("Left") != std::string::npos || pl.find("left") != std::string::npos || (pl.empty() && g_lastLeft);
					g_pendingHit = left ? 2 : 1;
				}
				if (g_on && e && e->holder == P()) {
					const int h = g_lastLeft ? 1 : 0;
					if (e->tag == "AttackWinStart") {
						g_hand[h].free = true;
					} else if (e->tag == "attackStop") {
						g_hand[h].stop = true;
						g_hand[h].free = true;
					}
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		AnimSink g_anim;

		void EnsureSink()
		{
			// re-added every few seconds: a load or a new 3D gives the player a new graph (an add is a no-op when present)
			if (auto* p = P(); p && (!g_sink || Now() - g_sinkAt > 5.0)) {
				g_sink = p->AddAnimationGraphEventSink(&g_anim) || g_sink;
				g_sinkAt = Now();
			}
		}

		void MeleeHit(bool a_left)
		{
			auto* p = P();
			if (!p) {
				return;
			}
			static const REL::Relocation<MeleeHit_t> fn{ REL::Offset(0x6307D0) };
			const float st0 = Av(p, RE::ActorValue::kStamina);
			fn(p, a_left, true);
			++g_hits;
			// the nearest hostile at the hit frame: where it is against the body's facing and the head's (a swing finds its target by the body)
			std::string nearest = "null";
			if (auto* pl = RE::ProcessLists::GetSingleton()) {
				float best = 1e9f;
				for (const auto& h : pl->highActorHandles) {
					auto act = h.get();
					if (!act || act.get() == p || act->IsDead() || !act->IsHostileToActor(p)) {
						continue;
					}
					const auto d = act->GetPosition() - p->GetPosition();
					const float xy = std::sqrt(d.x * d.x + d.y * d.y);
					if (xy < best) {
						best = xy;
						float b = std::atan2(d.x, d.y) - p->GetAngleZ();
						while (b > 3.14159265f) b -= 6.2831853f;
						while (b < -3.14159265f) b += 6.2831853f;
						nearest = std::format("{{\"id\":\"{:08X}\",\"dist\":{:.0f},\"bearing\":{:.2f},\"dz\":{:.0f}}}", act->GetFormID(), xy, b, d.z);
					}
				}
			}
			float headYaw = 0.0f;
			if (auto* head = HeadNode(p)) {
				const auto f = head->world.rotate * RE::NiPoint3{ 0.0f, 1.0f, 0.0f };
				headYaw = std::atan2(f.x, f.y);
			}
			Log(std::format("\"op\":\"melee_hit\",\"left\":{},\"count\":{},\"stamina_before\":{:.2f},\"foe\":{},\"body_yaw\":{:.3f},\"head_yaw\":{:.3f},{}", a_left, g_hits, st0, nearest, p->GetAngleZ(), headYaw, State(p)));
		}

		const std::map<std::string, RE::FormID> kActions{ { "right", 0x13005 }, { "left", 0x13004 }, { "rpower", 0x13383 }, { "lpower", 0x2E2F6 },
			{ "rrelease", 0x13454 }, { "lrelease", 0x13451 }, { "dual", 0x50C96 }, { "dualpower", 0x2E2F7 }, { "dualrelease", 0x50C97 }, { "rready", 0x13455 },
			{ "lready", 0x13452 }, { "rint", 0x13456 }, { "lint", 0x13453 }, { "draw", 0x132AF }, { "sheath", 0x46BAF }, { "blockhit", 0x13AF4 },
			{ "anticipate", 0x193CE }, { "voice", 0x13008 }, { "voicerelease", 0x13457 } };

		bool Act(const std::string& a_name, const char* a_why)
		{
			auto* p = P();
			RE::FormID id = 0;
			if (auto it = kActions.find(a_name); it != kActions.end()) {
				id = it->second;
			} else {
				id = static_cast<RE::FormID>(std::strtoul(a_name.c_str(), nullptr, 16));
			}
			auto* action = id ? RE::TESForm::LookupByID<RE::BGSAction>(id) : nullptr;
			if (!p || !action) {
				Log(std::format("\"op\":\"act\",\"action\":\"{}\",\"why\":\"{}\",\"ok\":false,\"error\":\"{}\"", a_name, a_why, !p ? "no player" : "no action form"));
				return false;
			}
			auto* d = RE::TESActionData::Create();
			if (!d) {
				return false;
			}
			d->source = RE::NiPointer<RE::TESObjectREFR>(p);
			d->action = action;
			const float st0 = Av(p, RE::ActorValue::kStamina);
			const bool  ok = d->Process();
			const std::string ev = d->animEvent.c_str() ? d->animEvent.c_str() : "";
			Log(std::format("\"op\":\"act\",\"action\":\"{}\",\"form\":\"{:08X}\",\"why\":\"{}\",\"ok\":{},\"anim_event\":\"{}\",\"result\":{},\"stamina_before\":{:.2f},{}", a_name, id,
				a_why, ok, ev, d->result, st0, State(p)));
			d->~TESActionData();
			RE::free(d);
			return ok;
		}

		void Block(bool a_on)
		{
			auto* p = P();
			if (!p) {
				return;
			}
			p->AsActorState()->actorState2.wantBlocking = a_on;
			const bool ok = p->NotifyAnimationGraph(a_on ? "blockStart" : "blockStop");
			if (a_on && !g_blocking) {
				g_blockSince = Now();
			}
			g_blocking = a_on;
			Log(std::format("\"op\":\"block\",\"on\":{},\"ok\":{},{}", a_on, ok, State(p)));
			// (in the game's log too: melee-guard batch-1118-0456 / -0937 ran `!atk block 2` twice and nothing anywhere said whether the guard went up)
			logger::info("attack: guard {} (the graph took {} {}; want-block {}, blocking {}, weapon drawn {})", a_on ? "held" : "let go", a_on ? "blockStart" : "blockStop",
				ok ? "yes" : "NO", static_cast<bool>(p->AsActorState()->actorState2.wantBlocking), p->IsBlocking(), p->AsActorState()->IsWeaponDrawn());
		}

		void Fire()
		{
			auto* p = P();
			auto* w = p ? p->GetEquippedObject(false) : nullptr;
			auto* weap = w ? w->As<RE::TESObjectWEAP>() : nullptr;
			if (!weap) {
				w = p ? p->GetEquippedObject(true) : nullptr;
				weap = w ? w->As<RE::TESObjectWEAP>() : nullptr;
			}
			if (!weap || !weap->IsBow()) {
				Log("\"op\":\"fire\",\"ok\":false,\"error\":\"no bow\"");
				return;
			}
			static const REL::Relocation<Fire_t> fn{ REL::Offset(0x2465B0) };
			auto* ammo = p->GetCurrentAmmo();
			const int n0 = AmmoCount(p);
			AimArrowNode(p);
			{
				HeadOverride head(p);
				fn(weap, p, ammo, nullptr, nullptr);
			}
			Log(std::format("\"op\":\"fire\",\"ok\":true,\"ammo\":\"{:08X}\",\"ammo_before\":{},\"ammo_after\":{},{}", ammo ? ammo->GetFormID() : 0, n0, AmmoCount(p), State(p)));
		}

		void Spell(bool a_left, RE::FormID a_target)
		{
			auto* p = P();
			auto* caster = p ? p->GetMagicCaster(a_left ? RE::MagicSystem::CastingSource::kLeftHand : RE::MagicSystem::CastingSource::kRightHand) : nullptr;
			auto* spell = caster ? caster->currentSpell : nullptr;
			if (!spell) {
				auto* eq = p ? p->GetEquippedObject(a_left) : nullptr;
				spell = eq ? eq->As<RE::SpellItem>() : nullptr;
			}
			if (!caster || !spell) {
				Log(std::format("\"op\":\"spell\",\"ok\":false,\"error\":\"{}\"", !caster ? "no caster" : "no spell"));
				return;
			}
			const float cost = spell->CalculateMagickaCost(p);
			if (Av(p, RE::ActorValue::kMagicka) < cost) {
				Log(std::format("\"op\":\"spell\",\"ok\":false,\"error\":\"magicka\",\"cost\":{:.2f},{}", cost, State(p)));
				return;
			}
			auto* tgt = a_target ? RE::TESForm::LookupByID<RE::TESObjectREFR>(a_target) : nullptr;
			p->AsActorValueOwner()->DamageActorValue(RE::ActorValue::kMagicka, cost);
			const auto was = AimCaster(p, a_left);
			{
				HeadOverride head(p);
				caster->CastSpellImmediate(spell, false, tgt, 1.0f, false, 0.0f, p);
			}
			Log(std::format("\"op\":\"spell\",\"ok\":true,\"spell\":\"{:08X}\",\"cost\":{:.2f},\"target\":\"{:08X}\",\"magic_node_was\":{},{}", spell->GetFormID(), cost, a_target, was, State(p)));
		}

		std::string CasterJson(RE::Actor* p, RE::MagicSystem::CastingSource a_src)
		{
			auto* c = p ? p->GetMagicCaster(a_src) : nullptr;
			if (!c) {
				return "null";
			}
			return std::format("{{\"spell\":\"{:08X}\",\"state\":{},\"timer\":{:.2f},\"cost\":{:.2f}}}", c->currentSpell ? c->currentSpell->GetFormID() : 0,
				static_cast<int>(c->state.get()), c->castingTimer, c->currentSpellCost);
		}

		void Info()
		{
			auto* p = P();
			if (!p) {
				return;
			}
			auto obj = [&](bool left) {
				auto* o = p->GetEquippedObject(left);
				return o ? std::format("{{\"id\":\"{:08X}\",\"type\":{}}}", o->GetFormID(), static_cast<int>(o->GetFormType())) : std::string("null");
			};
			auto* vr = p->GetVRNodeData();
			auto  pose = [](RE::NiAVObject* n) {
				if (!n) {
					return std::string("null");
				}
				const auto& r = n->world.rotate;
				return std::format("{{\"pos\":{},\"x\":[{:.2f},{:.2f},{:.2f}],\"y\":[{:.2f},{:.2f},{:.2f}],\"z\":[{:.2f},{:.2f},{:.2f}]}}", V3(n->world.translate), r.entry[0][0], r.entry[1][0],
					r.entry[2][0], r.entry[0][1], r.entry[1][1], r.entry[2][1], r.entry[0][2], r.entry[1][2], r.entry[2][2]);
			};
			Log(std::format("\"op\":\"info\",\"dual_want\":{},\"rdual\":{},\"ldual\":{},\"right\":{},\"left\":{},\"rcaster\":{},\"lcaster\":{},\"ammo\":{},\"want_block\":{},\"arrow_fire\":{},\"hmd\":{},\"spell_origin\":{},\"lshield\":{},\"rmagic\":{},\"node_mode\":{},{}", DualWanted(p), Caster(p, false) && Caster(p, false)->GetIsDualCasting(), Caster(p, true) && Caster(p, true)->GetIsDualCasting(), obj(false), obj(true),
				CasterJson(p, RE::MagicSystem::CastingSource::kRightHand), CasterJson(p, RE::MagicSystem::CastingSource::kLeftHand), AmmoCount(p),
				static_cast<bool>(p->AsActorState()->actorState2.wantBlocking), pose(vr ? vr->ArrowFireNode.get() : nullptr), pose(HeadNode(p)),
				pose(vr ? vr->SpellOrigin.get() : nullptr), pose(vr ? vr->LeftShieldOffsetNode.get() : nullptr),
				pose(Caster(p, false) ? Caster(p, false)->GetMagicNode() : nullptr), BowNodeMode(), State(p)));
		}

		void EquipSpell(RE::FormID a_spell, bool a_left)
		{
			auto* p = P();
			auto* sp = RE::TESForm::LookupByID<RE::SpellItem>(a_spell);
			auto* slot = RE::TESForm::LookupByID<RE::BGSEquipSlot>(a_left ? 0x13F43 : 0x13F42);
			auto* mgr = RE::ActorEquipManager::GetSingleton();
			if (!p || !sp || !mgr) {
				Log(std::format("\"op\":\"equip\",\"ok\":false,\"spell\":\"{:08X}\"", a_spell));
				return;
			}
			if (!p->HasSpell(sp)) {
				p->AddSpell(sp);
			}
			mgr->EquipSpell(p, sp, slot);
			Log(std::format("\"op\":\"equip\",\"ok\":true,\"spell\":\"{:08X}\",\"left\":{}", a_spell, a_left));
		}
	}

	namespace
	{
		// --- loadouts (the brain's "favourites" slots A and B), potions
		RE::BGSEquipSlot* HandSlot(bool a_left) { return RE::TESForm::LookupByID<RE::BGSEquipSlot>(a_left ? 0x13F43 : 0x13F42); }

		void EquipIn(RE::PlayerCharacter* p, RE::FormID a_id, bool a_left)
		{
			auto* mgr = RE::ActorEquipManager::GetSingleton();
			auto* cur = p->GetEquippedObject(a_left);
			if (a_id == 0) {  // an empty hand
				if (cur && cur->As<RE::TESBoundObject>()) {
					mgr->UnequipObject(p, cur->As<RE::TESBoundObject>(), nullptr, 1, HandSlot(a_left));
				}
				return;
			}
			if (cur && cur->GetFormID() == a_id) {
				return;
			}
			if (auto* sp = RE::TESForm::LookupByID<RE::SpellItem>(a_id)) {
				if (!p->HasSpell(sp)) {
					p->AddSpell(sp);
				}
				mgr->EquipSpell(p, sp, HandSlot(a_left));
				return;
			}
			auto* obj = RE::TESForm::LookupByID<RE::TESBoundObject>(a_id);
			if (!obj) {
				return;
			}
			if (p->GetInventoryCounts([&](RE::TESBoundObject& o) { return &o == obj; }).empty()) {
				p->AddObjectToContainer(obj, nullptr, 1, nullptr);
			}
			auto* w = obj->As<RE::TESObjectWEAP>();
			const bool two = w && (w->IsTwoHandedSword() || w->IsTwoHandedAxe() || w->IsBow() || w->IsCrossbow());
			mgr->EquipObject(p, obj, nullptr, 1, (w && !two) ? HandSlot(a_left) : nullptr);
		}

		void SetSlot(int a_slot)
		{
			auto* p = P();
			if (!p || a_slot < 0 || a_slot > 1 || !g_load[a_slot].set) {
				Log(std::format("\"op\":\"slot\",\"ok\":false,\"slot\":{}", a_slot));
				return;
			}
			if (a_slot != g_slot) {
				g_busyUntil = Now() + 0.9;
				g_busyKind = 1;
			}
			g_slot = a_slot;
			// (the left hand first: a two-handed right-hand item clears it)
			EquipIn(p, g_load[a_slot].l, true);
			EquipIn(p, g_load[a_slot].r, false);
			if (!p->AsActorState()->IsWeaponDrawn()) {
				p->DrawWeaponMagicHands(true);
			}
			Log(std::format("\"op\":\"slot\",\"ok\":true,\"slot\":{},\"r\":\"{:08X}\",\"l\":\"{:08X}\"", a_slot, g_load[a_slot].r, g_load[a_slot].l));
		}

		// "arm": a person going into a fight with nothing in the sword hand takes the best melee weapon they CARRY (never one
		// added), and a carried shield on the free arm with a one-handed one. Nothing changes when a hand already holds something
		// (the player's own choice: a bow, a spell, a staff). mq-run round 9, leg 4 (batch-1121-1550): the three bots met Mirmulnir
		// with empty hands from the m9f seed and every stroke the brain wanted was dropped (`strokes: hand:none`), for 6 minutes.
		void ArmSaid(const std::string& a_ans, const std::string& a_body)
		{
			g_armAns = a_ans;
			++g_armN;
			Log(a_body);
			logger::info("attack: arm #{}: {}", g_armN, a_ans);   // (the game's own log is kept in every run dir)
		}

		void Arm()
		{
			auto* p = P();
			if (!p) {
				return;
			}
			auto* mgr = RE::ActorEquipManager::GetSingleton();
			const bool drawn = p->AsActorState()->IsWeaponDrawn();
			if (auto* cur = p->GetEquippedObject(false)) {
				ArmSaid(std::format("kept {:08X} drawn {}", cur->GetFormID(), drawn),
					std::format("\"op\":\"arm\",\"ok\":true,\"kept\":\"{:08X}\",\"drawn\":{}", cur->GetFormID(), drawn));
				return;
			}
			RE::TESObjectWEAP* best = nullptr;
			RE::TESObjectARMO* shield = nullptr;
			int                weapons = 0;   // (every weapon carried, melee or not: "no melee weapon" with a bow in the pack reads differently)
			for (auto& [obj, n] : p->GetInventoryCounts([](RE::TESBoundObject& o) { return o.IsInventoryObject(); })) {
				if (!obj || n <= 0) {
					continue;
				}
				if (auto* w = obj->As<RE::TESObjectWEAP>()) {
					++weapons;
					const bool melee = w->IsOneHandedSword() || w->IsOneHandedDagger() || w->IsOneHandedAxe() || w->IsOneHandedMace() ||
					                   w->IsTwoHandedSword() || w->IsTwoHandedAxe();
					if (melee && (!best || w->GetAttackDamage() > best->GetAttackDamage())) {
						best = w;
					}
				} else if (auto* ar = obj->As<RE::TESObjectARMO>(); ar && ar->IsShield()) {
					if (!shield || ar->GetArmorRating() > shield->GetArmorRating()) {
						shield = ar;
					}
				}
			}
			if (!best) {
				ArmSaid(std::format("no melee weapon carried ({} other weapons)", weapons),
					std::format("\"op\":\"arm\",\"ok\":false,\"why\":\"no melee weapon carried\",\"weapons\":{}", weapons));
				return;
			}
			const bool two = best->IsTwoHandedSword() || best->IsTwoHandedAxe();
			mgr->EquipObject(p, best, nullptr, 1, two ? nullptr : HandSlot(false));
			const bool withShield = shield && !two && !p->GetEquippedObject(true);
			if (withShield) {
				mgr->EquipObject(p, shield);
			}
			ArmSaid(std::format("equipped {:08X} (damage {}) shield {:08X}", best->GetFormID(), best->GetAttackDamage(), withShield ? shield->GetFormID() : 0u),
				std::format("\"op\":\"arm\",\"ok\":true,\"r\":\"{:08X}\",\"damage\":{},\"shield\":\"{:08X}\"", best->GetFormID(), best->GetAttackDamage(),
					withShield ? shield->GetFormID() : 0u));
		}

		// "voice": a player who has learned a Shout's word puts the Shout on (the Magic menu's Shouts list; the game's own tip after the
		// first word asks for it). The Shout with the most words learned (TESForm kKnown on its words, as the eyes count them) goes on when
		// no Shout is on; one already on is kept (the player's choice). mq-run round 22, leg 4: MQ104 90 teaches Fus (TeachWord, UnlockWord)
		// and MQ104 100 waits for the player's cast of Unrelenting Force (MQ104PlayerScript.OnSpellCast): no bot had a Shout on
		// ("no shout equipped"), so none shouted and the games' engines ran the guards' scene to 105 without the server's 100.
		// `voice <SHOU hex>` (mq-run round 99): that Shout on, when a word of it is learned, whatever is on now (an objective that names a
		// Shout: MQ206's "Use your Dragonrend shout on Alduin" with Fire Breath or Unrelenting Force on, the player picks Dragonrend in the
		// Magic menu). None learned: refused, the one on is kept.
		bool VoiceNamed(RE::PlayerCharacter* p, RE::FormID a_shout)
		{
			auto* sh = RE::TESForm::LookupByID<RE::TESShout>(a_shout);
			if (!sh) {
				Log(std::format("\"op\":\"voice\",\"ok\":false,\"shout\":\"{:08X}\",\"why\":\"not a shout\"", a_shout));
				return false;
			}
			int known = 0;
			for (const auto& v : sh->variations) {
				known += v.word && (v.word->GetFormFlags() & (1u << 6)) != 0;  // (TESForm kKnown: the word learned)
			}
			if (known == 0) {
				Log(std::format("\"op\":\"voice\",\"ok\":false,\"shout\":\"{:08X}\",\"why\":\"no word of it learned\"", a_shout));
				return false;
			}
			auto* sel = p->GetActorRuntimeData().selectedPower;
			if (sel && sel->GetFormID() == a_shout) {
				Log(std::format("\"op\":\"voice\",\"ok\":true,\"kept\":\"{:08X}\"", a_shout));
				return true;
			}
			RE::ActorEquipManager::GetSingleton()->EquipShout(p, sh);
			Log(std::format("\"op\":\"voice\",\"ok\":true,\"shout\":\"{:08X}\",\"words\":{},\"named\":true", a_shout, known));
			return true;
		}

		void Voice(const std::string& a_arg = {})
		{
			auto* p = P();
			auto* dh = RE::TESDataHandler::GetSingleton();
			if (!p || !dh) {
				return;
			}
			if (!a_arg.empty()) {
				VoiceNamed(p, static_cast<RE::FormID>(std::strtoul(a_arg.c_str(), nullptr, 16)));
				return;
			}
			auto* sel = p->GetActorRuntimeData().selectedPower;
			if (sel && sel->Is(RE::FormType::Shout)) {
				Log(std::format("\"op\":\"voice\",\"ok\":true,\"kept\":\"{:08X}\"", sel->GetFormID()));
				return;
			}
			RE::TESShout* best = nullptr;
			int           bestKnown = 0;
			for (auto* sh : dh->GetFormArray<RE::TESShout>()) {
				if (!sh) {
					continue;
				}
				int known = 0;
				for (const auto& v : sh->variations) {
					known += v.word && (v.word->GetFormFlags() & (1u << 6)) != 0;  // (TESForm kKnown: the word learned)
				}
				if (known > bestKnown) {
					best = sh, bestKnown = known;
				}
			}
			if (!best) {
				Log("\"op\":\"voice\",\"ok\":false,\"why\":\"no word of any shout learned\"");
				return;
			}
			RE::ActorEquipManager::GetSingleton()->EquipShout(p, best);
			Log(std::format("\"op\":\"voice\",\"ok\":true,\"shout\":\"{:08X}\",\"words\":{}", best->GetFormID(), bestKnown));
		}

		// a potion that restores the actor value (health, stamina, magicka): the first one carried
		RE::AlchemyItem* PotionFor(RE::PlayerCharacter* p, RE::ActorValue a_av, int* a_count = nullptr)
		{
			RE::AlchemyItem* best = nullptr;
			int              total = 0;
			for (auto& [obj, n] : p->GetInventoryCounts([](RE::TESBoundObject& o) { return o.IsInventoryObject() && o.GetFormType() == RE::FormType::AlchemyItem; })) {
				auto* a = obj ? obj->As<RE::AlchemyItem>() : nullptr;
				if (!a || n <= 0 || a->IsPoison() || a->IsFood()) {
					continue;
				}
				for (auto* ef : a->effects) {
					if (ef && ef->baseEffect && ef->baseEffect->data.primaryAV == a_av && !ef->baseEffect->IsHostile()) {
						total += n;
						best = best ? best : a;
						break;
					}
				}
			}
			if (a_count) {
				*a_count = total;
			}
			return best;
		}

		void Quaff(const std::string& a_what)
		{
			auto* p = P();
			const auto av = a_what == "stamina" ? RE::ActorValue::kStamina : a_what == "magicka" ? RE::ActorValue::kMagicka : RE::ActorValue::kHealth;
			auto* pot = p ? PotionFor(p, av) : nullptr;
			const float before = Av(p, av);
			if (pot) {
				RE::ActorEquipManager::GetSingleton()->EquipObject(p, pot);
				g_busyUntil = Now() + 0.9;
				g_busyKind = 2;
			}
			Log(std::format("\"op\":\"quaff\",\"what\":\"{}\",\"ok\":{},\"potion\":\"{:08X}\",\"before\":{:.2f}", a_what, pot != nullptr, pot ? pot->GetFormID() : 0, before));
		}

		// the fixture's: n potions of each restore kind (the one whose first effect is nearest 50 points)
		void GivePotions(int a_n)
		{
			auto* p = P();
			auto* dh = RE::TESDataHandler::GetSingleton();
			if (!p || !dh) {
				return;
			}
			for (auto av : { RE::ActorValue::kHealth, RE::ActorValue::kStamina, RE::ActorValue::kMagicka }) {
				RE::AlchemyItem* best = nullptr;
				float            bestd = 1e9f;
				for (auto* a : dh->GetFormArray<RE::AlchemyItem>()) {
					if (!a || a->IsPoison() || a->IsFood() || a->effects.size() != 1 || !a->effects[0] || !a->effects[0]->baseEffect) {
						continue;
					}
					auto* me = a->effects[0]->baseEffect;
					if (me->data.primaryAV != av || me->IsHostile() || !a->GetName() || !*a->GetName()) {
						continue;
					}
					const float d = std::abs(a->effects[0]->effectItem.magnitude - 50.0f);
					if (d < bestd && std::string_view(a->GetName()).find("Potion") != std::string_view::npos) {
						bestd = d;
						best = a;
					}
				}
				if (best) {
					p->AddObjectToContainer(best, nullptr, a_n, nullptr);
				}
				Log(std::format("\"op\":\"givepotion\",\"av\":{},\"potion\":\"{:08X}\",\"name\":\"{}\",\"magnitude\":{:.1f}", static_cast<int>(av), best ? best->GetFormID() : 0,
					best ? best->GetName() : "", best ? best->effects[0]->effectItem.magnitude : 0.0f));
			}
		}
	}

	namespace
	{
		// a release: a fire-and-forget spell that is ready casts (a PC letting go of the button), one still charging is
		// cancelled; a concentration spell stops
		void Release(bool a_left)
		{
			const int h = a_left ? 1 : 0;
			auto*     p = P();
			auto*     c = Caster(p, a_left);
			g_casting[h] = false;
			if (!c) {
				return;
			}
			const int   st = static_cast<int>(c->state.get());
			const float mg = Av(p, RE::ActorValue::kMagicka);
			bool        cast = false;
			float       relCost = c->currentSpell ? c->currentSpell->CalculateMagickaCost(p) : 0.0f;
			const bool  wasConc = g_concentrating[h] || IsConcentration(c->currentSpell);
			if (g_concentrating[h] || IsConcentration(c->currentSpell)) {
				Interrupt(c);
			} else if (Now() - g_castAt[h] >= g_charge[h]) {
				PrimeCaster(p, a_left);
				auto* sp = c->currentSpell;
				const float cost = sp ? sp->CalculateMagickaCost(p) : 0.0f;
				relCost = cost;
				if (sp && mg >= cost) {
					c->state = RE::MagicCaster::State::kReady;
					c->SetDualCasting(false);  // (the engine sets a caster's dual flag again just after a dual cast has gone out: a single cast starts clean)
					AimCaster(p, a_left);
					HeadOverride head(p);
					cast = CastNow(c);
					// (the cost is paid in the charge / ready steps the VR hands skip: paid here, the engine's own figure)
					if (cast) {
						p->AsActorValueOwner()->DamageActorValue(RE::ActorValue::kMagicka, cost);
					}
				}
			} else {
				Interrupt(c);
			}
			g_concentrating[h] = false;
			Log(std::format("\"op\":\"release\",\"left\":{},\"state_was\":{},\"cast\":{},\"held\":{:.2f},\"charge\":{:.2f},\"magicka_before\":{:.2f},\"magicka_after\":{:.2f},\"cost\":{:.2f},\"dual\":false,\"conc\":{},{}", a_left, st, cast, Now() - g_castAt[h], g_charge[h], mg,
				Av(p, RE::ActorValue::kMagicka), relCost, wasConc, State(p)));
		}

		// `release both`: the held dual cast ends. A fire-and-forget spell that is charged is cast through the right caster with the engine's
		// dual flag set (the test, the flag on the actor and both casters, the dual cost charged); a concentration spell stops
		void ReleaseBoth()
		{
			auto* p = P();
			auto* c = Caster(p, false);
			g_casting[0] = g_casting[1] = false;
			g_dual = false;
			if (!c) {
				return;
			}
			const int   st = static_cast<int>(c->state.get());
			const float mg = Av(p, RE::ActorValue::kMagicka);
			const bool  wasConc = g_concentrating[0] || IsConcentration(c->currentSpell);
			bool        cast = false;
			DualInfo    d;
			if (wasConc) {
				d.test = c->GetIsDualCasting();
				d.cost = c->currentSpellCost;
				Interrupt(c);
				DualReset(p);
			} else if (Now() - g_castAt[0] >= g_charge[0]) {
				PrimeCaster(p, false);
				auto* sp = c->currentSpell;
				d = DualPrepare(p, c);
				if (sp && mg >= d.cost) {
					c->state = RE::MagicCaster::State::kReady;
					AimCaster(p, false);
					HeadOverride head(p);
					cast = CastNow(c);
					if (cast) {
						p->AsActorValueOwner()->DamageActorValue(RE::ActorValue::kMagicka, d.cost);
					}
				}
				DualReset(p);
			} else {
				Interrupt(c);
				DualReset(p);
			}
			g_concentrating[0] = g_concentrating[1] = false;
			Log(std::format("\"op\":\"release\",\"both\":true,\"state_was\":{},\"cast\":{},\"held\":{:.2f},\"charge\":{:.2f},\"dual\":{},\"retest\":{},\"base_cost\":{:.2f},\"cost\":{:.2f},\"conc\":{},\"magicka_before\":{:.2f},"
							"\"magicka_after\":{:.2f},{}",
				st, cast, Now() - g_castAt[0], g_charge[0], d.test, d.retest, d.base, d.cost, wasConc, mg, Av(p, RE::ActorValue::kMagicka), State(p)));
		}

		void CastBoth()
		{
			auto* p = P();
			auto* r = Caster(p, false);
			auto* eqR = p ? p->GetEquippedObject(false) : nullptr;
			auto* eqL = p ? p->GetEquippedObject(true) : nullptr;
			const bool same = eqR && eqL && eqR == eqL;
			{
				// the engine asks before the casters take the spell, and puts the answer on the process (Actor::SetWantDualCasting)
				static const REL::Relocation<DualTest_t>    test{ REL::Offset(0x63AF50) };
				static const REL::Relocation<SetWantDual_t> want{ REL::Offset(0x63AED0) };
				g_dualOk = p && (test(p) & 0xFF) != 0;
				if (p) {
					want(p, g_dualOk);
				}
			}
			if (eqR && eqR->As<RE::SpellItem>() && !same) {
				EquipSpell(eqR->GetFormID(), true);  // (the engine's dual test needs the same spell in both hands; the equip lands a frame or two later)
			}
			PrimeCaster(p, false);
			PrimeCaster(p, true);
			g_dual = true;
			const double now = Now();
			for (int h = 0; h < 2; ++h) {
				g_casting[h] = true;
				g_concentrating[h] = false;
				Mark(h, 6, false);
			}
			if (r && r->currentSpell) {
				g_charge[0] = g_charge[1] = r->castingTimer;
				g_castAt[0] = g_castAt[1] = now;
			}
			Log(std::format("\"op\":\"cast\",\"both\":true,\"engine_test\":{},\"same_spell\":{},\"right\":{},\"left\":{},\"dual_want\":{},{}", g_dualOk, same, CasterJson(p, RE::MagicSystem::CastingSource::kRightHand),
				CasterJson(p, RE::MagicSystem::CastingSource::kLeftHand), DualWanted(p), State(p)));
		}

		// what a spell costs, as the engine reports it, with no cast (the fixture's cost grid: skills set by the console)
		void CostOf(RE::FormID a_id)
		{
			auto* p = P();
			auto* sp = RE::TESForm::LookupByID<RE::SpellItem>(a_id);
			if (!p || !sp) {
				Log(std::format("\"op\":\"costof\",\"ok\":false,\"spell\":\"{:08X}\"", a_id));
				return;
			}
			static const REL::Relocation<DualCost_t> dcost{ REL::Offset(0x3D0FA0) };
			const auto  sk = sp->GetAssociatedSkill();
			const float calc = sp->CalculateMagickaCost(p);
			const float dual = dcost(p->AsActorValueOwner(), calc);
			Log(std::format("\"op\":\"costof\",\"ok\":true,\"spell\":\"{:08X}\",\"name\":\"{}\",\"calc\":{:.3f},\"dual_calc\":{:.3f},\"stored\":{},\"manual\":{},\"skill_av\":{},\"skill\":{:.2f},"
							"\"cast_type\":{},\"delivery\":{},\"charge\":{:.3f},\"spell_type\":{},\"magicka\":{:.2f},\"magicka_max\":{:.2f},\"nodual\":{}",
				a_id, sp->GetName() ? sp->GetName() : "", calc, dual, sp->data.costOverride, sp->data.flags.any(RE::SpellItem::SpellFlag::kCostOverride), static_cast<int>(sk), Av(p, sk),
				static_cast<int>(sp->GetCastingType()), static_cast<int>(sp->GetDelivery()), sp->GetChargeTime(), static_cast<int>(sp->GetSpellType()), Av(p, RE::ActorValue::kMagicka),
				p->GetActorValueMax(RE::ActorValue::kMagicka), sp->data.flags.any(RE::SpellItem::SpellFlag::kNoDualCastMods)));
		}

		void DualTestLog()
		{
			auto* p = P();
			if (!p) {
				return;
			}
			static const REL::Relocation<DualTest_t> test{ REL::Offset(0x63AF50) };
			auto*                                    eqR = p->GetEquippedObject(false);
			auto*                                    eqL = p->GetEquippedObject(true);
			auto*                                    r = Caster(p, false);
			auto*                                    l = Caster(p, true);
			Log(std::format("\"op\":\"dualtest\",\"test\":{},\"want\":{},\"right\":\"{:08X}\",\"left\":\"{:08X}\",\"rdual\":{},\"ldual\":{},\"rstate\":{},\"lstate\":{}", (test(p) & 0xFF) != 0, DualWanted(p),
				eqR ? eqR->GetFormID() : 0, eqL ? eqL->GetFormID() : 0, r && r->GetIsDualCasting(), l && l->GetIsDualCasting(), r ? static_cast<int>(r->state.get()) : -1,
				l ? static_cast<int>(l->state.get()) : -1));
		}

		void UpdateCasters()
		{
			auto* p = P();
			for (int h = 0; h < 2; ++h) {
				auto* c = Caster(p, h == 1);
				if (!c) {
					continue;
				}
				const int st = static_cast<int>(c->state.get());
				{
					// who turns a caster's dual flag on and off (the engine does it itself when both hands hold one spell and the school's perk is there): every change is logged
					static int s_dual[2]{ -1, -1 };
					static int s_want = -1;
					const int  dualNow = c->GetIsDualCasting() ? 1 : 0, wantNow = DualWanted(p) ? 1 : 0;
					if (dualNow != s_dual[h] || (h == 0 && wantNow != s_want)) {
						Log(std::format("\"op\":\"dual_flag\",\"left\":{},\"on\":{},\"want\":{},\"state\":{},\"spell\":\"{:08X}\",\"mine\":{}", h == 1, dualNow, wantNow, st, c->currentSpell ? c->currentSpell->GetFormID() : 0u, g_dual));
						s_dual[h] = dualNow;
						if (h == 0) {
							s_want = wantNow;
						}
					}
				}
				if (g_casting[h] && st != g_lastState[h]) {
					Log(std::format("\"op\":\"caster_state\",\"left\":{},\"state\":{},\"timer\":{:.2f}", h == 1, st, c->castingTimer));
				}
				g_lastState[h] = st;
				if (!g_casting[h]) {
					continue;
				}
				AimCaster(p, h == 1);
				// a concentration spell starts as soon as it is ready and runs while held (the PC's held button)
				if (!g_concentrating[h]) {
					PrimeCaster(p, h == 1);
				}
				if (g_dual && h == 1) {  // (a dual cast runs through the right caster; the left only keeps its node aimed)
					continue;
				}
				if (!g_concentrating[h] && IsConcentration(c->currentSpell) && Now() - g_castAt[h] >= g_charge[h]) {
					DualInfo d;
					if (g_dual) {
						d = DualPrepare(p, c);
					} else {
						c->SetDualCasting(false);
					}
					c->state = RE::MagicCaster::State::kReady;
					const float mg = Av(p, RE::ActorValue::kMagicka);
					HeadOverride head(p);
					g_concentrating[h] = CastNow(c);
					Log(std::format("\"op\":\"concentrate\",\"left\":{},\"ok\":{},\"both\":{},\"dual\":{},\"base_cost\":{:.2f},\"calc_cost\":{:.3f},\"caster\":{},\"magicka_before\":{:.2f},{}", h == 1,
						g_concentrating[h], g_dual, d.test, d.base, c->currentSpell ? c->currentSpell->CalculateMagickaCost(p) : 0.0f,
						CasterJson(p, h == 1 ? RE::MagicSystem::CastingSource::kLeftHand : RE::MagicSystem::CastingSource::kRightHand), mg, State(p)));
				}
			}
		}
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!atk", 0) != 0) {
			return false;
		}
		std::istringstream in(a_cmd.substr(4));
		std::string        verb, arg;
		in >> verb >> arg;
		const double now = Now();
		if (verb == "off") {
			g_on = false;
			Log("\"op\":\"off\"");
			return true;
		}
		if (!REL::Module::IsVR()) {
			// (every engine call here is a SkyrimVR 1.4.15 address and the aim is the VR nodes': a flat game's bot attacks with its keys and
			// mouse instead; docs/design/flat-players.md)
			Log(std::format("\"op\":\"{}\",\"refused\":\"not VR\"", verb));
			return true;
		}
		if (verb == "sheathe") {
			// (the use assist, not a fight: the driver stays as it is) Put the weapon away: with a weapon drawn the hand's activate pick
			// leaves from the weapon's offset node (+0x6B0030, docs/re/INTERACTION.md), not the aim node the pilot's hand model points,
			// and a bot fresh from a fight pressed use on the Sanctum boss's body for minutes with nothing under the pick
			// (stall-mq103-100-take, 11-17: the HMD's pick on the body, the right hand's on nothing). The same call SetSlot draws with.
			auto* p = P();
			const bool drawn = p && p->AsActorState()->IsWeaponDrawn();
			if (drawn) {
				p->DrawWeaponMagicHands(false);
			}
			Log(std::format("\"op\":\"sheathe\",\"was_drawn\":{}", drawn));
			return true;
		}
		if (verb == "voice") {  // the best learned Shout on, when none is; `voice <SHOU>` that one (a menu choice: not an attack, so not held by the vote)
			Voice(arg);
			return true;
		}
		if (vote::Holding() && verb != "on" && verb != "off") {
			// (the slow vote hold: no attack is offered before the party decides, as for a person: fighting controls are off; the server
			// refuses a blow too)
			vote::NotOffered("attack");
			Log(std::format("\"op\":\"{}\",\"refused\":\"vote\"", verb));
			return true;
		}
		g_on = true;
		EnsureSink();
		InstallArrowHook();
		const bool left = arg == "left";
		if (verb == "on") {
			Log(std::format("\"op\":\"on\",\"sink\":{}", g_sink));
		} else if (verb == "light") {
			g_lastLeft = left;
			Mark(left ? 1 : 0, 1, false);
			Act(left ? "left" : "right", "light");
		} else if (verb == "power") {
			g_lastLeft = left;
			Mark(left ? 1 : 0, 2, true);
			Act(left ? "lpower" : "rpower", "power");
		} else if (verb == "bash") {
			g_lastLeft = false;
			Mark(0, 3, false);
			const bool was = g_blocking;
			Block(true);  // (fresh each time: a right attack is a bash only while the graph is in its block start)
			Act("right", "bash");
			if (!was) {
				g_blockUntil = now + 1.0;
			}
		} else if (verb == "block") {
			if (arg == "off") {
				Block(false);
				g_blockUntil = 0.0;
			} else {
				Block(true);
				const double secs = arg == "on" || arg.empty() ? 0.0 : std::atof(arg.c_str());
				g_blockUntil = secs > 0.0 ? now + secs : 0.0;
			}
		} else if (verb == "draw") {
			std::string t;
			in >> t;
			g_lastLeft = false;
			if (!t.empty()) {
				g_aim = static_cast<RE::FormID>(std::strtoul(t.c_str(), nullptr, 16));
			}
			g_drawAt = now;
			g_bowHeld = true;
			Mark(0, 5, false);
			Act("right", "bow draw");
			const double secs = std::atof(arg.c_str());
			g_looseAt = secs > 0.0 ? now + secs : 0.0;
		} else if (verb == "aim") {  // "aim <target hex>" | "aim off" | "aim axis x|y|z"
			if (arg == "pitch") {  // "aim pitch <deg down>": with no aim target, the head's forward tilted down (a summon needs the ground in its aim)
				float pitch = 0.0f;
				in >> pitch;
				g_aimPitch = pitch;
			} else if (arg == "axis") {
				std::string ax;
				in >> ax;
				g_aimAxis = ax == "x" ? 0 : ax == "z" ? 2 : 1;
			} else {
				g_aim = arg == "off" ? 0 : static_cast<RE::FormID>(std::strtoul(arg.c_str(), nullptr, 16));
			}
			Log(std::format("\"op\":\"aim\",\"target\":\"{:08X}\",\"axis\":{},\"pitch\":{:.1f}", g_aim, g_aimAxis, g_aimPitch));
		} else if (verb == "shout") {  // "shout": ActionVoice 00013008 for the equipped shout (no button is held: the first word)
			Act("voice", "shout");
		} else if (verb == "info") {
			Info();
		} else if (verb == "equip") {  // "equip <spell hex> right|left"
			std::string hand;
			in >> hand;
			EquipSpell(static_cast<RE::FormID>(std::strtoul(arg.c_str(), nullptr, 16)), hand == "left");
		} else if (verb == "loose") {
			g_looseAt = 0.0;
			g_bowHeld = false;
			Act("rrelease", "bow loose");
		} else if (verb == "cast" || verb == "release") {
			std::string secs;
			in >> secs;
			const int h = left ? 1 : 0;
			if (arg == "both" && verb == "cast") {
				CastBoth();
				const double sc = std::atof(secs.c_str());
				g_releaseAt[0] = sc > 0.0 ? now + sc : 0.0;
				g_releaseAt[1] = 0.0;
			} else if (verb == "release" && (arg == "both" || g_dual)) {
				g_releaseAt[0] = g_releaseAt[1] = 0.0;
				ReleaseBoth();
			} else if (verb == "cast") {
				auto* p = P();
				PrimeCaster(p, left);
				auto* c = Caster(p, left);
				g_casting[h] = true;
				g_concentrating[h] = false;
				Mark(h, 6, false);
				if (c && !c->currentSpell) {  // (the engine's own action selects the hand's spell; its graph part fails in VR)
					Act(left ? "left" : "right", "cast select");
				}
				if (c && c->currentSpell) {
					// ActorMagicCaster::StartChargeImpl (+0x5453D0) and StartReadyImpl interrupt the cast (and clear the spell)
					// when the actor's graph has no charge state, as the VR player's hands cast without one: the driver keeps
					// the spell's charge time itself and casts through the caster's own cast step (+0x550B20) when it has
					// passed; a release before then casts nothing (a PC letting go early)
					g_charge[h] = c->castingTimer;
					g_castAt[h] = now;
				}
				Log(std::format("\"op\":\"cast\",\"left\":{},\"caster\":{},{}", left, CasterJson(p, left ? RE::MagicSystem::CastingSource::kLeftHand : RE::MagicSystem::CastingSource::kRightHand), State(p)));
				const double s = std::atof(secs.c_str());
				g_releaseAt[h] = s > 0.0 ? now + s : 0.0;
			} else {
				g_releaseAt[h] = 0.0;
				Release(left);
			}
		} else if (verb == "costof") {  // "costof <spell hex>": the engine's CalculateMagickaCost for the player now (no cast)
			CostOf(static_cast<RE::FormID>(std::strtoul(arg.c_str(), nullptr, 16)));
		} else if (verb == "dualtest") {  // the engine's dual-cast test (+0x63AF50) and the flags, no cast
			DualTestLog();
		} else if (verb == "loadout") {  // "loadout a|b <right id|0> <left id|0>": the slot the brain's equip choice swaps to
			std::string r, l;
			in >> r >> l;
			auto& ld = g_load[arg == "b" ? 1 : 0];
			ld.r = static_cast<RE::FormID>(std::strtoul(r.c_str(), nullptr, 16));
			ld.l = static_cast<RE::FormID>(std::strtoul(l.c_str(), nullptr, 16));
			ld.set = true;
			Log(std::format("\"op\":\"loadout\",\"slot\":\"{}\",\"r\":\"{:08X}\",\"l\":\"{:08X}\"", arg, ld.r, ld.l));
		} else if (verb == "slot") {  // "slot a|b": equip that loadout
			SetSlot(arg == "b" ? 1 : 0);
		} else if (verb == "quaff") {  // "quaff health|stamina|magicka"
			Quaff(arg);
		} else if (verb == "potions") {  // "potions <n>": the fixture's stock of restore potions
			GivePotions((std::max)(1, std::atoi(arg.c_str())));
		} else if (verb == "arm") {  // the best carried melee weapon (and shield) into an empty sword hand
			Arm();
		} else if (verb == "ready") {  // weapons out
			if (auto* p = P()) {
				p->DrawWeaponMagicHands(true);
			}
		} else if (verb == "act") {
			Act(arg, "act");
		} else if (verb == "hit") {
			MeleeHit(left);
		} else if (verb == "fire") {
			Fire();
		} else if (verb == "spell") {
			std::string t;
			in >> t;
			Spell(left, static_cast<RE::FormID>(std::strtoul(t.c_str(), nullptr, 16)));
		} else {
			Log(std::format("\"op\":\"unknown\",\"cmd\":\"{}\"", verb));
		}
		return true;
	}

	void Update(float)
	{
		if (!g_on) {
			return;
		}
		EnsureSink();
		if (g_pendingHit) {
			const bool left = g_pendingHit == 2;
			g_pendingHit = 0;
			MeleeHit(left);
		}
		const double now = Now();
		UpdateCasters();
		if (g_blocking) {  // a PC's block is held while the button is: VR's own update drops it (blockStop) without one
			static double s_last = 0.0;
			if (auto* p = P()) {
				p->AsActorState()->actorState2.wantBlocking = true;
				if (!p->IsBlocking() && now - s_last > 0.15) {
					s_last = now;
					p->NotifyAnimationGraph("blockStart");
				}
			}
		}
		if (g_blockUntil > 0.0 && now >= g_blockUntil) {
			g_blockUntil = 0.0;
			Block(false);
		}
		if (g_looseAt > 0.0 && now >= g_looseAt) {
			g_looseAt = 0.0;
			g_bowHeld = false;
			Act("rrelease", "bow loose (timed)");
		}
		for (int h = 0; h < 2; ++h) {
			if (g_releaseAt[h] > 0.0 && now >= g_releaseAt[h]) {
				g_releaseAt[h] = 0.0;
				if (g_dual) {
					ReleaseBoth();
				} else {
					Release(h == 1);
				}
			}
		}
	}

	bool Active() { return g_on; }

	bool GuardHeld() { return g_on && g_blocking; }

	std::string StateJson()
	{
		auto* p = P();
		const double now = Now();
		std::string  hands;
		for (int h = 0; h < 2; ++h) {
			const auto& d = g_hand[h];
			hands += std::format("{}{{\"kind\":{},\"age\":{:.3f},\"power\":{},\"free\":{},\"stop\":{}}}", h ? "," : "", d.kind, d.t0 > -50.0 ? now - d.t0 : -1.0, d.power, d.free, d.stop);
		}
		int potions[3]{ 0, 0, 0 };
		static double s_potT = -100.0;
		static int    s_pot[3]{ 0, 0, 0 };
		if (p && now - s_potT > 1.0) {  // (the inventory walk: once a second)
			s_potT = now;
			int k = 0;
			for (auto av : { RE::ActorValue::kHealth, RE::ActorValue::kStamina, RE::ActorValue::kMagicka }) {
				PotionFor(p, av, &s_pot[k++]);
			}
		}
		std::copy(std::begin(s_pot), std::end(s_pot), potions);
		return std::format("{{\"on\":{},\"slot\":{},\"busy\":{},\"busy_kind\":{},\"blocking\":{},\"block_age\":{:.3f},\"bow_held\":{:.3f},\"casting\":[{},{}],\"cast_age\":[{:.3f},{:.3f}],\"charge\":[{:.3f},{:.3f}],"
			"\"concentrating\":[{},{}],\"dual\":{},\"hands\":[{}],\"potions\":[{},{},{}],\"loadouts\":[{},{}],\"arm\":{{\"n\":{},\"said\":\"{}\"}}}}",
			g_on, g_slot, now < g_busyUntil, now < g_busyUntil ? g_busyKind : 0, g_blocking, g_blocking ? now - g_blockSince : -1.0, g_bowHeld ? now - g_drawAt : -1.0, g_casting[0], g_casting[1],
			g_casting[0] ? now - g_castAt[0] : -1.0, g_casting[1] ? now - g_castAt[1] : -1.0, g_charge[0], g_charge[1], g_concentrating[0], g_concentrating[1], g_dual, hands, potions[0], potions[1], potions[2],
			g_load[0].set, g_load[1].set, g_armN, g_armAns);
	}
}
