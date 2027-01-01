#include "Gym.h"
#include "MainThread.h"

#include "Clock.h"
#include "Travel.h"

#include "Doors.h"
#include "Npcs.h"
#include "Net.h"
#include "Avatars.h"
#include "Eyes.h"
#include "Quests.h"
#include "ServerMadeRules.h"
#include "Pickpocket.h"
#include "Spawns.h"
#include "StatePipe.h"
#include "Vote.h"
#include "Gates.h"

#include "GymWords.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <deque>
#include <map>
#include <mutex>
#include <set>
#include <sstream>

namespace shieldkin::gym
{
	namespace
	{
		struct State
		{
			std::mutex                        m;
			std::vector<RE::FormID>           refs, items, quests;
			std::map<std::string, RE::FormID> placed;
			std::deque<std::string>           events;
			bool                              worn = false;
			bool                              sinks = false;
		};
		State g;
		std::mutex              g_questStandInM;
		std::set<std::uint32_t> g_questStandIn;  // `!gym questitem`: bases a scene's fixture treats as quest items (Arbitration reads them)

		std::int64_t NowMs() { return std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::system_clock::now().time_since_epoch()).count(); }

		std::atomic<std::int64_t> g_quicksaveAt{ 0 };  // when `!gym quicksave` reached the handler (ms; 0 none pending): OnSaveGame logs the engine's save

		void Push(std::string a_json)
		{
			std::scoped_lock l(g.m);
			g.events.push_back(std::move(a_json));
			while (g.events.size() > 96) {
				g.events.pop_front();
			}
		}

		std::string Esc(const char* a_s)
		{
			std::string out;
			for (const char* p = a_s ? a_s : ""; *p; ++p) {
				out += (*p == '"' || *p == '\\' || static_cast<unsigned char>(*p) < 0x20) ? ' ' : *p;
			}
			return out;
		}

		RE::FormID Hex(const std::string& a_s) { return static_cast<RE::FormID>(std::strtoul(a_s.c_str(), nullptr, 16)); }

		// (`!gym move`) once the moved reference's 3D is in, warp its havok bodies to it (the engine's Update3DPosition(true)); a frame at
		// a time, up to 120 frames. Logs the bound before and after (a body left behind shows as a bound spanning both places).
		void WarpWhenLoaded(RE::FormID a_id, int a_try)
		{
			mainthread::Post("gym.warp", mainthread::Kind::kWorld, [a_id, a_try] {
				auto* r = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_id);
				if (!r) {
					return;
				}
				auto* root = r->Get3D();
				if (!root) {
					if (a_try < 120) {
						WarpWhenLoaded(a_id, a_try + 1);
					} else {
						logger::warn("gym: move {:08X}: no 3D after 120 frames: its havok body not warped", a_id);
					}
					return;
				}
				const float before = root->worldBound.radius;
				r->Update3DPosition(true);
				logger::info("gym: move {:08X}: havok body warped to the reference after {} frame(s) (bound radius {:.0f} -> {:.0f})", a_id, a_try, before,
					root->worldBound.radius);
			});
		}

		struct Sink :
			RE::BSTEventSink<RE::TESActivateEvent>,
			RE::BSTEventSink<RE::TESContainerChangedEvent>,
			RE::BSTEventSink<RE::TESFurnitureEvent>,
			RE::BSTEventSink<RE::TESEquipEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESActivateEvent* e, RE::BSTEventSource<RE::TESActivateEvent>*) override
			{
				if (e && e->objectActivated && e->actionRef) {
					Push(std::format("{{\"t\":{},\"k\":\"activate\",\"ref\":\"{:08X}\",\"base\":\"{:08X}\",\"by\":\"{:08X}\"}}", NowMs(), e->objectActivated->GetFormID(),
						e->objectActivated->GetBaseObject() ? e->objectActivated->GetBaseObject()->GetFormID() : 0u, e->actionRef->GetFormID()));
				}
				return RE::BSEventNotifyControl::kContinue;
			}
			RE::BSEventNotifyControl ProcessEvent(const RE::TESContainerChangedEvent* e, RE::BSTEventSource<RE::TESContainerChangedEvent>*) override
			{
				if (e) {
					Push(std::format("{{\"t\":{},\"k\":\"moved\",\"item\":\"{:08X}\",\"from\":\"{:08X}\",\"to\":\"{:08X}\",\"n\":{}}}", NowMs(), e->baseObj, e->oldContainer, e->newContainer, e->itemCount));
				}
				return RE::BSEventNotifyControl::kContinue;
			}
			RE::BSEventNotifyControl ProcessEvent(const RE::TESFurnitureEvent* e, RE::BSTEventSource<RE::TESFurnitureEvent>*) override
			{
				if (e && e->actor && e->targetFurniture) {
					Push(std::format("{{\"t\":{},\"k\":\"furniture\",\"actor\":\"{:08X}\",\"ref\":\"{:08X}\",\"enter\":{}}}", NowMs(), e->actor->GetFormID(), e->targetFurniture->GetFormID(),
						e->type.get() == RE::TESFurnitureEvent::FurnitureEventType::kEnter ? 1 : 0));
				}
				return RE::BSEventNotifyControl::kContinue;
			}
			RE::BSEventNotifyControl ProcessEvent(const RE::TESEquipEvent* e, RE::BSTEventSource<RE::TESEquipEvent>*) override
			{
				if (e && e->actor) {
					Push(std::format("{{\"t\":{},\"k\":\"equip\",\"actor\":\"{:08X}\",\"item\":\"{:08X}\",\"on\":{}}}", NowMs(), e->actor->GetFormID(), e->baseObject, e->equipped ? 1 : 0));
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		};
		Sink g_sink;

		std::string Items(RE::TESObjectREFR* a_ref, const std::vector<RE::FormID>& a_bases)
		{
			std::string out;
			if (a_bases.empty() || !a_ref) {
				return "{}";
			}
			// (mq-run round 286) every watched base is in the report, 0 when none is held: a hand-in that takes the item away left it out of the
			// report and the scene's "gone" check read "unknown" in all three games (questshare-handin, round 269)
			std::map<RE::FormID, std::int32_t> held;
			for (const auto& [obj, n] : a_ref->GetInventoryCounts()) {
				if (obj) {
					held[obj->GetFormID()] += n;
				}
			}
			std::set<RE::FormID> done;
			for (auto b : a_bases) {
				if (done.insert(b).second) {
					const auto it = held.find(b);
					out += std::format("{}\"{:08X}\":{}", out.empty() ? "" : ",", b, it == held.end() ? 0 : (std::max)(it->second, 0));
				}
			}
			return "{" + out + "}";
		}
	}

	void Start()
	{
		if (g.sinks) {
			return;
		}
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			g.sinks = true;
			src->AddEventSink<RE::TESActivateEvent>(static_cast<RE::BSTEventSink<RE::TESActivateEvent>*>(&g_sink));
			src->AddEventSink<RE::TESContainerChangedEvent>(static_cast<RE::BSTEventSink<RE::TESContainerChangedEvent>*>(&g_sink));
			src->AddEventSink<RE::TESFurnitureEvent>(static_cast<RE::BSTEventSink<RE::TESFurnitureEvent>*>(&g_sink));
			src->AddEventSink<RE::TESEquipEvent>(static_cast<RE::BSTEventSink<RE::TESEquipEvent>*>(&g_sink));
		}
	}

	// The checkpoint (a cave exterior) loads with the host's wolves in combat; the engine's player in-combat flag then outlives the cell change,
	// because the wolves unload still holding the player as their combat target (gym batch-1101-0659: host "in combat" at every start, minutes
	// after the coc, with no hostile within 4000 units). Only the NPC authority (the host) runs that AI, so only its player shows the flag.
	// StopCombat (never disable/kill) on: the named ids (even unloaded), every actor in the process lists that is in combat or targets the
	// player or a body; then the player. Logs who held the flag, and the flag before and after, so a run proves the cause.
	void Calm(const std::vector<RE::FormID>& a_ids)
	{
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* lists = RE::ProcessLists::GetSingleton();
		if (!player) {
			return;
		}
		const bool before = player->IsInCombat();
		std::string held;
		int         n = 0;
		auto        calm = [&](RE::Actor* a, const char* why) {
            if (!a || a == player || a->IsDead() || shieldkin::avatars::IsBody(a)) {
                return;
            }
            const auto tgt = a->GetActorRuntimeData().currentCombatTarget.get();
            const bool theirs = tgt && (tgt.get() == player || shieldkin::avatars::IsBody(tgt.get()));
            if (std::string_view(why) == "id" || a->IsInCombat() || theirs) {
                held += std::format(" {:08X}({}{}{})", a->GetFormID(), why, a->IsInCombat() ? ",cmb" : "", theirs ? ",tgt" : "");
                a->StopCombat();
                ++n;
            }
		};
		for (auto id : a_ids) {
			calm(RE::TESForm::LookupByID<RE::Actor>(id), "id");
		}
		if (lists) {
			for (auto* list : { &lists->highActorHandles, &lists->middleHighActorHandles, &lists->middleLowActorHandles, &lists->lowActorHandles }) {
				for (auto& h : *list) {
					if (auto a = h.get()) {
						calm(a.get(), "list");
					}
				}
			}
		}
		player->StopCombat();
		logger::info("gym: calm: player in combat {} -> {}; stopped {} actor(s):{}", before, player->IsInCombat(), n, held.empty() ? " none" : held);
	}

	namespace
	{
		// ---- `!gym probe <ref>`: why the activate pick finds nothing at a thing (a dev diagnostic; logs only, changes nothing) ----------
		std::string RefDesc(const RE::TESObjectREFR* a_ref)
		{
			if (!a_ref) {
				return "\"-\"";
			}
			const auto* b = a_ref->GetBaseObject();
			return std::format("{{\"ref\":\"{:08X}\",\"base\":\"{:08X}\",\"type\":{},\"name\":\"{}\"}}", a_ref->GetFormID(), b ? b->GetFormID() : 0u,
				b ? static_cast<int>(b->GetFormType()) : -1, Esc(a_ref->GetName()));
		}

		// Every body a thin Havok ray meets from a_from along a_dir out to a_len (up to 6, nearest first), each re-cast from just past the last
		// hit: distance, collision layer, the reference (its base, form type, name) or "-" (the cell's own geometry with no reference).
		std::string RayHits(RE::bhkWorld* a_world, std::uint32_t a_group, std::uint32_t a_layer, RE::NiPoint3 a_from, const RE::NiPoint3& a_dir, float a_len)
		{
			std::string out;
			const float s = RE::bhkWorld::GetWorldScale();
			float       gone = 0.0f;
			for (int i = 0; i < 6 && gone < a_len; ++i) {
				RE::bhkPickData pick;
				const auto      to = a_from + a_dir * (a_len - gone);
				pick.rayInput.from = RE::hkVector4(a_from.x * s, a_from.y * s, a_from.z * s, 0.0f);
				pick.rayInput.to = RE::hkVector4(to.x * s, to.y * s, to.z * s, 0.0f);
				pick.rayInput.filterInfo.filter = a_group | a_layer;
				{
					RE::BSReadLockGuard lock(a_world->worldLock);
					a_world->PickObject(pick);
				}
				if (!pick.rayOutput.HasHit()) {
					break;
				}
				const float        d = pick.rayOutput.hitFraction * (a_len - gone);
				const auto*        col = pick.rayOutput.rootCollidable;
				RE::TESObjectREFR* ref = col ? RE::TESHavokUtilities::FindCollidableRef(*col) : nullptr;
				out += std::format("{}{{\"d\":{:.1f},\"layer\":{},\"hit\":{}}}", out.empty() ? "" : ",", gone + d, col ? static_cast<int>(col->GetCollisionLayer()) : -1,
					RefDesc(ref));
				gone += d + 2.0f;
				a_from = a_from + a_dir * (d + 2.0f);
			}
			return "[" + out + "]";
		}

		// The engine's own activate pick (CrosshairPickData::Pick, VR +0x3BA0C0: the sphere cast, the thin ray's exact pick, the fuzzy pick and
		// Valid(); docs/re/INTERACTION.md section 2) from an origin along a unit direction, into device slot a_dev; what it stored there. The slot
		// is recomputed by PickCrosshairReference next frame, so the real hands' picks are untouched.
		std::string EnginePick(RE::bhkWorld* a_world, const RE::NiPoint3& a_from, const RE::NiPoint3& a_dir, int a_dev)
		{
			auto* pick = RE::CrosshairPickData::GetSingleton();
			if (!pick || !a_world || !REL::Module::IsVR()) {  // (Pick is SkyrimVR 1.4.15's address, SE 25591)
				return "null";
			}
			using Pick_t = void (*)(RE::CrosshairPickData*, RE::bhkWorld*, const RE::NiPoint3*, const RE::NiPoint3*, int);
			static const REL::Relocation<Pick_t> fn{ REL::Offset(0x3BA0C0) };
			fn(pick, a_world, &a_from, &a_dir, a_dev);
			const auto  t = pick->target[a_dev].get();
			const float dist = *reinterpret_cast<const float*>(reinterpret_cast<const std::uint8_t*>(pick) + 0x68 + 4 * a_dev);
			const auto& c = pick->collisionPoint[a_dev];
			return std::format("{{\"target\":{},\"dist\":{:.1f},\"point\":[{:.1f},{:.1f},{:.1f}]}}", RefDesc(t.get()), dist, c.x, c.y, c.z);
		}

		void Probe(RE::FormID a_id)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_id);
			auto* cell = player ? player->GetParentCell() : nullptr;
			auto* world = cell ? cell->GetbhkWorld() : nullptr;
			if (!player || !ref || !world) {
				logger::info("gym: probe {:08X}: no {}", a_id, !player ? "player" : !ref ? "such reference" : "havok world");
				return;
			}
			const auto v3 = [](const RE::NiPoint3& p) { return std::format("[{:.1f},{:.1f},{:.1f}]", p.x, p.y, p.z); };
			// the thing: its 3D, open state, activation flags, lock, the load door's far side
			auto*       base = ref->GetBaseObject();
			auto*       root = ref->Get3D();
			const auto* xf = ref->extraList.GetByType<RE::ExtraFlags>();
			const auto* tp = ref->extraList.GetByType<RE::ExtraTeleport>();
			std::string tele = "null";
			if (tp && tp->teleportData) {
				auto other = tp->teleportData->linkedDoor.get();
				tele = std::format("{{\"door\":\"{:08X}\",\"pos\":{},\"flags\":{}}}", other ? other->GetFormID() : 0u, v3(tp->teleportData->position),
					static_cast<int>(tp->teleportData->flags));
			}
			int open = -1;
			if (base && base->Is(RE::FormType::Door)) {
				open = static_cast<int>(RE::BGSOpenCloseForm::GetOpenState(ref));
			}
			const RE::NiPoint3 centre = root ? root->worldBound.center : ref->GetPosition();
			const std::string  thing = std::format(
                "\"thing\":{},\"pos\":{},\"angleZ\":{:.3f},\"3d\":{},\"bound\":{{\"c\":{},\"r\":{:.1f}}},\"disabled\":{},\"deleted\":{},\"open\":{},\"locked\":{},"
                "\"lockLevel\":{},\"xflags\":{},\"blockActivate\":{},\"teleport\":{},\"cell\":\"{:08X}\"",
                RefDesc(ref), v3(ref->GetPosition()), ref->GetAngleZ(), root != nullptr, v3(centre), root ? root->worldBound.radius : 0.0f, ref->IsDisabled(), ref->IsDeleted(),
                open, ref->IsLocked(), static_cast<int>(ref->GetLockLevel()), xf ? xf->flags.underlying() : 0u, xf ? xf->IsActivationBlocked() : false, tele,
                ref->GetParentCell() ? ref->GetParentCell()->GetFormID() : 0u);
			// where the rays start: the eye (the HMD node, or the camera), the right hand's pick node (PrimaryMagicAimNode: the ray A uses)
			auto*        vr = REL::Module::IsVR() ? player->GetVRNodeData() : nullptr;
			RE::NiPoint3 eye = player->GetPosition() + RE::NiPoint3{ 0.0f, 0.0f, 120.0f };
			if (vr && vr->HmdNode) {
				eye = vr->HmdNode->world.translate;
			}
			RE::NiPoint3 hand = eye, handDir{ 0.0f, 1.0f, 0.0f };
			if (vr && vr->PrimaryMagicAimNode) {
				const auto& w = vr->PrimaryMagicAimNode->world;
				hand = w.translate;
				handDir = { w.rotate.entry[0][1], w.rotate.entry[1][1], w.rotate.entry[2][1] };
			}
			RE::CFilter f{};
			player->GetCollisionFilterInfo(f);
			const std::uint32_t group = f.filter & 0xFFFF0000u;   // the player's own group: never hits itself
			// the frame's own picks as PickCrosshairReference (+0x6D2A30) left them, before this probe writes any slot, and its gates: the
			// pick runs only with DAT_141F83200 +0x160 and +0x170 both 0 (else the slots keep their old values), and clears all three slots
			// unless the camera test (+0x877B00 on DAT_142F8A888) and +0x72C0C0 on DAT_142F8AAA8 (its +0x1A0 object's byte 99 == 0) pass
			std::string frame;
			if (const auto* cp = RE::CrosshairPickData::GetSingleton()) {
				for (int d = 0; d < 3; ++d) {
					const auto t = cp->target[d].get();
					frame += std::format("{}{}", d ? "," : "", RefDesc(t.get()));
				}
			}
			std::string gates = "null";
			{
				const auto base_ = REL::Module::get().base();
				const auto g1 = *reinterpret_cast<std::uintptr_t*>(base_ + 0x1F83200);
				const auto cam = *reinterpret_cast<std::uintptr_t*>(base_ + 0x2F8A888);
				const auto ctl = *reinterpret_cast<std::uintptr_t*>(base_ + 0x2F8AAA8);
				const auto rd32 = [](std::uintptr_t p, std::size_t o) { return p ? *reinterpret_cast<const std::int32_t*>(p + o) : -1; };
				const auto rd64 = [](std::uintptr_t p, std::size_t o) { return p ? *reinterpret_cast<const std::uintptr_t*>(p + o) : 0; };
				const bool camOk = cam && (rd64(cam, 0x108) || rd64(cam, 0xC0) || rd64(cam, 0x110) || rd64(cam, 0x118) || rd64(cam, 0x128));
				const auto obj = rd64(ctl, 0x1A0);
				const int  b99 = obj ? *reinterpret_cast<const std::uint8_t*>(obj + 99) : -1;
				// (weapon drawn: the hand's pick node is then the drawn weapon's offset node, not PrimaryMagicAimNode: +0x6B0030, INTERACTION.md)
				gates = std::format("{{\"g160\":{},\"g170\":{},\"cam\":{},\"ctl1A0\":{},\"byte99\":{},\"main\":{},\"drawn\":{}}}", rd32(g1, 0x160), rd32(g1, 0x170), camOk, obj != 0,
					b99, *reinterpret_cast<const std::uint32_t*>(reinterpret_cast<const std::uint8_t*>(player) + 0x6D4), player->AsActorState()->IsWeaponDrawn());
			}
			std::string out = std::format("gym: probe {{{},\"frame\":[{}],\"gates\":{},\"feet\":{},\"eye\":{},\"hand\":{},\"handDir\":{},\"handPickNow\":{}", thing, frame, gates,
				v3(player->GetPosition()), v3(eye), v3(hand), v3(handDir), EnginePick(world, hand, handDir, 1));
			// each origin toward the 3D's middle and the reference's origin: the plain ray (the pick's layer 44, line of sight 41) and the engine's pick
			const RE::NiPoint3 aimAt[2] = { centre, ref->GetPosition() };
			const char*        aimNm[2] = { "centre", "origin" };
			const RE::NiPoint3 fromAt[2] = { eye, hand };
			const char*        fromNm[2] = { "eye", "hand" };
			for (int o = 0; o < 2; ++o) {
				for (int a = 0; a < 2; ++a) {
					auto        d = aimAt[a] - fromAt[o];
					const float len = d.Length();
					if (len < 1.0f) {
						continue;
					}
					d = d / len;
					out += std::format(",\"{}->{}\":{{\"dist\":{:.1f},\"pick44\":{},\"los\":{},\"engine\":{}}}", fromNm[o], aimNm[a], len,
						RayHits(world, group, 44u, fromAt[o], d, len + 120.0f), RayHits(world, group, static_cast<std::uint32_t>(RE::COL_LAYER::kLOS), fromAt[o], d, len + 120.0f),
						EnginePick(world, fromAt[o], d, o == 0 ? 2 : 1));
				}
			}
			logger::info("{}}}", out);
		}

		// (r676/r686) the engine's verdict on one `!gym jump`, not the hand-over's: off the ground (IsInMidair) on a frame from the next one
		// on, within 0.6 s, or not, with the take-off's conditions read at the press (+0x733140 before Actor::Jump: the controller's kCanJump
		// (+0x218 bit 10) or a mount, not sneaking, actorState1 0x100 (sprinting) clear). Bounded: one main-thread job a frame, 0.6 s at most.
		struct JumpVerdict
		{
			std::chrono::steady_clock::time_point at;
			int                                   frames = 0;
			bool                                  canJump = false, sneaking = false, flag100 = false, mounted = false;
		};

		void WatchTakeOff(JumpVerdict a_v)
		{
			mainthread::Post("gym.jump.verdict", mainthread::Kind::kWorld, [a_v]() mutable {  // (a job posted from a job runs the next frame)
				auto*        p = RE::PlayerCharacter::GetSingleton();
				const double secs = std::chrono::duration<double>(std::chrono::steady_clock::now() - a_v.at).count();
				++a_v.frames;
				if (p && p->IsInMidair()) {
					logger::info("gym: jump: left the ground ({} frames, {:.2f} s after the hand-over)", a_v.frames, secs);
				} else if (!p || secs >= 0.6 || a_v.frames >= 120) {
					logger::info("gym: jump: no take-off (canJump={} sneaking={} flag100={} mounted={}; {} frames, {:.2f} s)", a_v.canJump ? 1 : 0,
						a_v.sneaking ? 1 : 0, a_v.flag100 ? 1 : 0, a_v.mounted ? 1 : 0, a_v.frames, secs);
				} else {
					WatchTakeOff(a_v);
				}
			});
		}
	}

	bool QuestStandIn(std::uint32_t a_base)
	{
		std::scoped_lock q(g_questStandInM);
		return !g_questStandIn.empty() && g_questStandIn.contains(a_base);
	}

	bool Dev(const std::string& a_args)
	{
		std::istringstream in(a_args);
		std::string        verb, tok;
		in >> verb;
		std::vector<RE::FormID> ids;
		auto                    rest = [&] {
            ids.clear();
            while (in >> tok) {
                ids.push_back(Hex(tok));
            }
		};
		if (verb == "watch") {
			rest();
			std::scoped_lock l(g.m);
			g.refs = ids;
		} else if (verb == "travelto") {
			// the pilot's wish to get near a far point (a player's map pick): party travel chooses the trip and proposes it (Travel.h)
			std::string ws;
			float       x{}, y{};
			if (in >> ws >> x >> y) {
				travel::Want(Hex(ws), x, y);
			}
		} else if (verb == "travelask") {
			// the race scene's ask at a shared moment (Travel.h RaceAsk)
			std::string   mk;
			std::int64_t at{};
			if (in >> mk >> at) {
				travel::RaceAsk(Hex(mk), at);
			}
		} else if (verb == "hire") {
			// the carriage race's hire at a shared moment (Travel.h RaceHire)
			std::string   dest;
			std::int64_t at{};
			if (in >> dest >> at) {
				travel::RaceHire(Hex(dest), at);
			}
		} else if (verb == "mappick") {
			// a player's click on a map marker and Yes to "Fast travel?": the map is opened and its confirm run (Travel.h MapPick)
			if (in >> tok) {
				travel::MapPick(Hex(tok));
			}
		} else if (verb == "items") {
			rest();
			std::scoped_lock l(g.m);
			g.items = ids;
		} else if (verb == "quest") {
			rest();
			std::scoped_lock l(g.m);
			g.quests = ids;
		} else if (verb == "worn") {
			in >> tok;
			std::scoped_lock l(g.m);
			g.worn = tok == "on";
		} else if (verb == "select") {
			int         n = -1;
			std::string menu;
			in >> n;
			std::getline(in >> std::ws, menu);   // (the rest of the line: a menu's name, "Dialogue Menu" by default)
			shieldkin::eyes::SelectLine(menu.empty() ? "Dialogue Menu" : menu, n);
		} else if (verb == "item") {   // `!gym item <menu> <base hex>`: that menu's highlight onto the entry of that item (the read skill's book in the InventoryMenu)
			std::string menu;
			in >> menu >> tok;
			if (!menu.empty() && !tok.empty()) {
				shieldkin::eyes::SelectItem(menu, Hex(tok));
			}
		} else if (verb == "open") {   // `!gym open <menu>`: show a menu the way its button does (the read skill's InventoryMenu: the Items button of the tween menu)
			std::string menu;
			in >> menu;
			if (auto* q = RE::UIMessageQueue::GetSingleton(); q && !menu.empty()) {
				q->AddMessage(RE::BSFixedString(menu), RE::UI_MESSAGE_TYPE::kShow, nullptr);
				logger::info("gym: open {}", menu);
			}
		} else if (verb == "ballot") {   // `!gym ballot <i,j,..> [lock]`: rank the open vote's options and lock in, as the vote box's buttons do (a bot's vote skill)
			std::string               list, lock;
			std::vector<std::uint8_t> ranking;
			in >> list >> lock;
			for (std::size_t at = 0; at < list.size();) {
				const auto comma = list.find(',', at);
				ranking.push_back(static_cast<std::uint8_t>(std::atoi(list.substr(at, comma - at).c_str())));
				at = comma == std::string::npos ? list.size() : comma + 1;
			}
			shieldkin::vote::Cast(ranking, lock == "lock");
		} else if (verb == "topic" || verb == "press") {   // choose line n the way the menu's list does (the trigger does not, in VR): see Eyes.cpp DoActivateLine
			int         n = -1;
			std::string menu;
			in >> n;
			std::getline(in >> std::ws, menu);
			shieldkin::eyes::ActivateLine(menu.empty() ? "Dialogue Menu" : menu, n, verb == "topic" ? 1 : 2);
		} else if (verb == "call") {   // a menu's own callback by name, e.g. `!gym call ContainerMenu TakeAllItems` (what its Take All button calls)
			std::string       menu, cb;
			std::vector<double> nums;
			int               flag = -1;   // a trailing true / false: a bool argument (ItemTransfer's viewingContainer)
			in >> menu >> cb;
			for (std::string t; in >> t;) {
				if (t == "true" || t == "false") {
					flag = t == "true" ? 1 : 0;
				} else {
					nums.push_back(std::strtod(t.c_str(), nullptr));
				}
			}
			if (!menu.empty() && !cb.empty()) {
				shieldkin::eyes::CallMenu(menu, cb, nums, flag);
			}
		} else if (verb == "invoke") {   // a method of a clip in a menu's movie, e.g. `!gym invoke GiftMenu _root.Menu_mc.inventoryLists.showItemsList`
			std::string       menu, path;
			std::vector<double> nums;
			in >> menu >> path;
			for (double d; in >> d;) {
				nums.push_back(d);
			}
			if (!menu.empty() && !path.empty()) {
				shieldkin::eyes::InvokeMenu(menu, path, nums);
			}
		} else if (verb == "calm") {   // `!gym calm [ids]`: end the player's fight without removing anyone (a scene's pre-state; see docs/design/interaction-gym.md)
			rest();
			Calm(ids);
		} else if (verb == "move") {   // `!gym move <ref> <x> <y> <z>` (FIXTURE): disable, move, enable in one main-thread task
			// (read-book: three separately queued papyrus calls (SetPosition, Disable, Enable) left the book on the table in some games and
			// put it back ~1000 off by the wardrobe in others seconds after the setup's check, its 3D and havok body elsewhere: batch-1117-1302
			// `!gym probe 001060AF`, host (-654,-401,141), Bjorn (-720,-396,51), Freya (86,350,64))
			float x = 0, y = 0, z = 0;
			in >> tok >> x >> y >> z;
			const auto id = Hex(tok);
			mainthread::Post("gym.move", mainthread::Kind::kWorld, [id, x, y, z] {
				auto* r = RE::TESForm::LookupByID<RE::TESObjectREFR>(id);
				if (!r) {
					logger::warn("gym: move {:08X}: no such reference", id);
					return;
				}
				r->Disable();
				r->SetPosition(RE::NiPoint3{ x, y, z });
				npcs::ShowHeld(r, "moved by the gym");  // (r1034)
				const auto p = r->GetPosition();
				logger::info("gym: move {:08X} to {:.0f},{:.0f},{:.0f}: now at {:.0f},{:.0f},{:.0f} (disabled, moved, enabled)", id, x, y, z, p.x, p.y, p.z);
				// (round 13) its havok body too: read-book's start bound was centred between the table and the shelf (-311,-131, radius 639)
				// in every game (batch-1123-1233): the 3D moved, the collision body stayed on the shelf, and when the physics woke (a mate's
				// body near it) the book went back to the shelf in the games that had not read it yet. Once its 3D is in, the engine's own
				// warp (Update3DPosition(true), vfunc 0x3F) puts the bodies where the reference is; tried each frame for up to 2 s.
				WarpWhenLoaded(id, 0);
			});
		} else if (verb == "use") {   // `!gym use <ref>`: our player activates the ref as a person's use does (the base's Activate and our hooks on it: the slow vote hold's check that nothing is used)
			in >> tok;
			const auto id = Hex(tok);
			mainthread::Post("gym.use", mainthread::Kind::kWorld, [id] {
				auto* r = RE::TESForm::LookupByID<RE::TESObjectREFR>(id);
				auto* p = RE::PlayerCharacter::GetSingleton();
				if (!r || !p) {
					logger::warn("gym: use {:08X}: no such reference", id);
					return;
				}
				// (as a person's button: the engine's activate input does nothing while the activate control is off, which the slow vote hold
				// turns off. ActivateRef itself skips that check, and in the hold it returned true without reaching the base's Activate (our
				// hooks never saw it: batch-1118-0937), so the control is checked here as the input handler checks it)
				if (auto* cm = RE::ControlMap::GetSingleton(); cm && !(cm->GetRuntimeData().enabledControls.underlying() &
				                                                         static_cast<std::uint32_t>(RE::UserEvents::USER_EVENT_FLAG::kActivate))) {
					logger::info("gym: use {:08X} ({}): the activate control is off", id, r->GetName());
					if (vote::Holding()) {
						vote::NotOffered("activate");
					}
					return;
				}
				const bool ok = r->ActivateRef(p, 0, nullptr, 1, false);
				logger::info("gym: use {:08X} ({}): the engine's activate returned {}", id, r->GetName(), ok);
			});
		} else if (verb == "jump") {   // `!gym jump` (round 519): the player jumps as the jump key makes it, with no window focus (GymWords.h)
			mainthread::Post("gym.jump", mainthread::Kind::kWorld, [] {
				auto* p = RE::PlayerCharacter::GetSingleton();
				auto* pc = RE::PlayerControls::GetSingleton();
				auto* ui = RE::UI::GetSingleton();
				auto* cm = RE::ControlMap::GetSingleton();
				gymwords::JumpState s;
				s.player = p != nullptr;
				s.handler = pc && pc->jumpHandler;
				s.menuPaused = ui && ui->numPausesGame > 0;
				s.controlsOn = cm && (cm->GetRuntimeData().enabledControls.underlying() & static_cast<std::uint32_t>(RE::UserEvents::USER_EVENT_FLAG::kJumping)) != 0;
				s.midair = p && p->IsInMidair();
				if (const char* why = gymwords::JumpRefusal(s)) {
					logger::info("gym: jump: refused ({})", why);
					return;
				}
				// The jump key's own event (Space, a press: value 1, held 0) into PlayerControls' jump handler, as the input loop hands it: the
				// handler's checks, the jump action and its height and timing are the engine's. No teleport, no velocity set here.
				auto* ev = RE::ButtonEvent::Create(RE::INPUT_DEVICE::kKeyboard, RE::UserEvents::GetSingleton()->jump, 0x39, 1.0f, 0.0f);
				if (!ev) {
					logger::info("gym: jump: refused (no input event)");
					return;
				}
				JumpVerdict v;  // (the engine's take-off conditions, read before the hand-over)
				const auto* ctrl = p->GetCharController();
				const auto* st = p->AsActorState();
				v.canJump = ctrl && ctrl->flags.all(RE::CHARACTER_FLAGS::kCanJump);
				v.sneaking = st && st->actorState1.sneaking;
				v.flag100 = st && st->actorState1.sprinting;
				v.mounted = p->IsOnMount();
				// (r676/r686; the only path since r732) on VR CommonLib's ProcessButton is the handler's vtable slot 4 (+0x7310B0, the right
				// stick's jump: it jumps only when the event's stick y (+0x2C) > 0.85, and ButtonEvent::Create zeroes it), so no word jumped
				// there since round 519; the button's jump is slot 6 (+0x730F60: the jump event, value != 0, held 0 -> +0x733140 -> Actor::Jump
				// +0x5DA540). SE/AE keep ProcessButton, CommonLib's correct slot there. (The 2-index RelocateVirtual reads the vtable at offset 0;
				// the SE/AE index is unused on VR.) Measured on 12-13 with the former gate on: 323 of 464 presses off the ground within 3 frames
				// (batch-1213-1422), 1448 of 1710 in leg 03 (batch-1213-2003; the misses the engine's canJump=0, or a press already in the air);
				// with ProcessButton on VR, 21 of 6135. [Experimental] JumpSlotFix is gone (r732).
				const bool slot6 = REL::Module::IsVR();
				const bool can = pc->jumpHandler->CanProcess(ev);
				if (can) {
					if (slot6) {
						REL::RelocateVirtual<void(RE::PlayerInputHandler*, RE::ButtonEvent*, RE::PlayerControlsData*)>(0x04, 0x06, pc->jumpHandler, ev, &pc->data);
					} else {
						pc->jumpHandler->ProcessButton(ev, &pc->data);
					}
				}
				ev->~ButtonEvent();
				RE::free(ev);
				if (!can) {
					logger::info("gym: jump: refused (the jump handler declines the event)");
					return;
				}
				float spd = 0.0f;
				p->GetGraphVariableFloat("Speed", spd);
				const auto at = p->GetPosition();
				logger::info("gym: jump: handed at ({:.0f},{:.0f},{:.0f}) speed {:.0f} ({})", at.x, at.y, at.z, spd, slot6 ? "slot 6" : "ProcessButton");
				v.at = std::chrono::steady_clock::now();
				WatchTakeOff(v);
			});
		} else if (verb == "quicksave") {   // `!gym quicksave` (round 519): the save F5 makes, with no window focus. Never the console's `save`: it hung the games (tools/linux/gym-quicksave.sh)
			mainthread::Post("gym.quicksave", mainthread::Kind::kWorld, [] {
				auto* mc = RE::MenuControls::GetSingleton();
				if (!mc || !mc->quickSaveLoadHandler) {
					logger::info("gym: quicksave: refused (no quicksave handler)");
					return;
				}
				// F5's own event (the Quicksave user event, a press) into MenuControls' quick save/load handler: the path the key reaches, with
				// the engine's own checks (combat, menus, a save already running). The runner confirms by the new Quicksave file.
				auto* ev = RE::ButtonEvent::Create(RE::INPUT_DEVICE::kKeyboard, RE::UserEvents::GetSingleton()->quicksave, 0x3F, 1.0f, 0.0f);
				if (!ev) {
					logger::info("gym: quicksave: refused (no input event)");
					return;
				}
				const bool can = mc->quickSaveLoadHandler->CanProcess(ev);
				const bool took = can && mc->quickSaveLoadHandler->ProcessButton(ev);
				ev->~ButtonEvent();
				RE::free(ev);
				if (!can) {
					logger::info("gym: quicksave: refused (the quicksave handler declines the event)");
					return;
				}
				g_quicksaveAt.store(NowMs());
				logger::info("gym: quicksave: requested (the handler returned {})", took);
			});
		} else if (verb == "probe") {   // `!gym probe <ref>`: log why the activate pick does or does not find it (Probe above; a dev diagnostic)
			in >> tok;
			const auto id = Hex(tok);
			mainthread::Post("gym.probe", mainthread::Kind::kWorld, [id] { Probe(id); });
		} else if (verb == "clear") {
			{
				std::scoped_lock l(g.m);
				g.refs.clear(), g.items.clear(), g.quests.clear(), g.placed.clear(), g.events.clear();
				g.worn = false;
			}
			std::scoped_lock q(g_questStandInM);
			g_questStandIn.clear();
		} else if (verb == "questitem") {   // FIXTURE: these bases stand in for quest items (QuestStandIn, Gym.h)
			rest();
			std::scoped_lock q(g_questStandInM);
			g_questStandIn.insert(ids.begin(), ids.end());
			logger::info("gym: {} item base(s) stand in for quest items (fixture)", ids.size());
		} else if (verb == "stock") {   // `!gym stock <ref> <base> <n>`: the ref's inventory becomes exactly n of base (0 empties it). A scene's pre-state for a container
			// (gym-1101-0309: the console's `<ref>.removeallitems` / `<ref>.additem` never changed the chest in any game, as the lock by console never took)
			std::string refTok, baseTok;
			int         n = 0;
			in >> refTok >> baseTok >> n;
			const auto refId = Hex(refTok), baseId = Hex(baseTok);
			mainthread::Post("gym.stock", mainthread::Kind::kWorld, [refId, baseId, n] {  // (changes a container: the main thread)
				auto* r = spawns::RefOf(refId);  // (r1015: a server-made one by its NetId; a placed one as before)
				auto* b = RE::TESForm::LookupByID<RE::TESBoundObject>(baseId);
				if (!r || !b) {
					logger::warn("gym: stock {:08X}: no reference {} or base {:08X}", refId, r ? "ok" : "found", baseId);
					return;
				}
				std::vector<std::pair<RE::TESBoundObject*, int>> have;
				for (const auto& [obj, cnt] : r->GetInventoryCounts()) {
					if (obj && cnt > 0) {
						have.emplace_back(obj, static_cast<int>(cnt));
					}
				}
				for (const auto& [obj, cnt] : have) {
					r->RemoveItem(obj, cnt, RE::ITEM_REMOVE_REASON::kRemove, nullptr, nullptr);
				}
				if (n > 0) {
					r->AddObjectToContainer(b, nullptr, n, nullptr);
				}
				int now = 0;
				for (const auto& [obj, cnt] : r->GetInventoryCounts()) {
					if (obj && obj->GetFormID() == baseId) {
						now = static_cast<int>(cnt);
					}
				}
				logger::info("gym: stock {:08X}: cleared {} kind(s), wants {} of {:08X}, now holds {}", refId, have.size(), n, baseId, now);
			});
		} else if (verb == "gift" || verb == "pocket") {   // (r1015) `!gym gift|pocket <ref|NetId> <base>`: our player gives one of it (from its own
			// inventory, as the gift menu moves it), or takes one from the pocket (as the menu's take asks), of a placed actor or a server-made one
			std::string refTok, baseTok;
			in >> refTok >> baseTok;
			const auto refId = Hex(refTok), baseId = Hex(baseTok);
			mainthread::Post("gym.act", mainthread::Kind::kWorld, [refId, baseId, gift = verb == "gift"] {
				auto* r = spawns::ActorOf(refId);
				auto* b = RE::TESForm::LookupByID<RE::TESBoundObject>(baseId);
				auto* p = RE::PlayerCharacter::GetSingleton();
				if (!r || !b || !p) {
					logger::warn("gym: {} {:08X}: no actor {} or base {:08X}", gift ? "gift" : "pocket", refId, r ? "ok" : "found", baseId);
					return;
				}
				logger::info("gym: {} {:08X} ({:08X} here): {:08X}", gift ? "gift" : "pocket", refId, r->GetFormID(), baseId);
				if (gift) {
					p->RemoveItem(b, 1, RE::ITEM_REMOVE_REASON::kStoreInContainer, nullptr, r);
				} else {
					pickpocket::Attempt(r, b);
				}
			});
		} else if (verb == "place") {
			std::string tag, base;
			float       f = 0, r = 0, u = 0;
			in >> tag >> base >> f >> r >> u;
			const auto baseId = Hex(base);
			mainthread::Post("gym.place", mainthread::Kind::kWorld, [tag, baseId, f, r, u] {  // (places a reference: the main thread)
				auto* p = RE::PlayerCharacter::GetSingleton();
				auto* b = RE::TESForm::LookupByID<RE::TESBoundObject>(baseId);
				if (!p || !b) {
					logger::warn("gym: place {}: no player or base {:08X}", tag, baseId);
					return;
				}
				const float yaw = p->GetAngleZ();
				auto        pos = p->GetPosition();
				pos.x += std::sin(yaw) * f + std::cos(yaw) * r;
				pos.y += std::cos(yaw) * f - std::sin(yaw) * r;
				pos.z += u;
				auto ref = p->PlaceObjectAtMe(b, false);
				if (!ref) {
					logger::warn("gym: place {}: not placed", tag);
					return;
				}
				ref->SetPosition(pos);
				{
					std::scoped_lock l(g.m);
					g.placed[tag] = ref->GetFormID();
				}
				logger::info("gym: placed {} = {:08X} (base {:08X}) at {:.0f},{:.0f},{:.0f}", tag, ref->GetFormID(), baseId, pos.x, pos.y, pos.z);
			});
		} else {
			logger::warn("gym: unknown '!gym {}'", a_args);
		}
		return true;
	}

	std::string Json()
	{
		auto* player = RE::PlayerCharacter::GetSingleton();
		std::vector<RE::FormID> refs, items, quests;
		std::map<std::string, RE::FormID> placed;
		std::string events;
		bool        worn;
		{
			std::scoped_lock l(g.m);
			refs = g.refs, items = g.items, quests = g.quests, placed = g.placed, worn = g.worn;
			for (const auto& e : g.events) {
				events += (events.empty() ? "" : ",") + e;
			}
		}
		std::string rj, qj, pj, wj, oj;
		for (auto id : refs) {
			// (a NetId: a runtime spawn every game placed, the server's own among them: fights.rs)
			RE::TESObjectREFR* r = shieldkin::servermade::Made(id) ? static_cast<RE::TESObjectREFR*>(shieldkin::spawns::Lookup(id)) : RE::TESForm::LookupByID<RE::TESObjectREFR>(id);
			if (!r) {
				rj += std::format("{}\"{:08X}\":null", rj.empty() ? "" : ",", id);
				continue;
			}
			const auto st = RE::BGSOpenCloseForm::GetOpenState(r);
			// (NPC fidelity, docs/design/npc-authority.md) an actor's behaviour as this game shows it: where, facing, the animation graph's key
			// variables, drawn, furniture/sit, whom it fights; the gym compares the three games' samples (gym_run.py npc_fidelity)
			std::string npc = "null";
			if (auto* a = r->As<RE::Actor>(); a && a != player) {
				float spd = 0.0f, dir = 0.0f;
				bool  atk = false, blk = false;
				a->GetGraphVariableFloat("Speed", spd);
				a->GetGraphVariableFloat("Direction", dir);
				a->GetGraphVariableBool("IsAttacking", atk);
				a->GetGraphVariableBool("IsBlocking", blk);
				std::string tgt;
				if (auto t = a->GetActorRuntimeData().currentCombatTarget.get(); t) {
					if (t.get() == player) {
						tgt = "p:" + shieldkin::net::MyName();
					} else if (shieldkin::avatars::IsBody(t.get())) {
						tgt = "p:" + shieldkin::net::NameOf(shieldkin::avatars::PlayerOf(t.get()));
					} else {
						tgt = std::format("n:{:08X}", shieldkin::quests::ToServer(shieldkin::npcs::ListId(t.get())));  // (r1011: a server-made one by its NetId, the same in every game)
					}
				}
				const auto  furnp = a->GetOccupiedFurniture().get();
				auto*       furn = furnp.get();
				auto*       st2 = a->AsActorState();
				npc = std::format("{{\"yaw\":{:.3f},\"spd\":{:.0f},\"dir\":{:.0f},\"atk\":{},\"blk\":{},\"snk\":{},\"drawn\":{},\"furn\":\"{:08X}\",\"sit\":{},\"rh\":\"{:08X}\",\"tgt\":\"{}\",\"cmb\":{},\"hos\":{},\"rep\":{}}}",
					a->GetAngleZ(), spd, dir, atk ? 1 : 0, blk ? 1 : 0, a->IsSneaking() ? 1 : 0, st2 && st2->IsWeaponDrawn() ? 1 : 0,
					furn ? shieldkin::quests::ToServer(furn->GetFormID()) : 0u, static_cast<int>(st2 ? st2->GetSitSleepState() : RE::SIT_SLEEP_STATE::kNormal),
					[&]() -> std::uint32_t { auto* rh = a->GetEquippedObject(false); return rh ? rh->GetFormID() : 0u; }(),
					tgt, a->IsInCombat() ? 1 : 0, player && a->IsHostileToActor(player) ? 1 : 0, shieldkin::npcs::IsReplica(a) ? 1 : 0);
				// (round 463) the authority's furniture as it came here: the server's seat timeline for gym_run.seat_fidelity
				if (std::uint32_t sf = 0; !npc.empty() && npc.back() == '}' && shieldkin::npcs::AuthorityFurniture(shieldkin::npcs::ListId(a), &sf)) {
					npc.insert(npc.size() - 1, std::format(",\"sfurn\":\"{:08X}\"", sf ? shieldkin::quests::ToServer(sf) : 0u));
				}
			}
			const auto two = quests::TwoStateOpenOf(r);   // (a two-state activator's isOpen: -1 not one)
			const auto pz = doors::ReadPuzzle(r);         // (a puzzle's face or a keyhole solved: -1 none)
			rj += std::format("{}\"{:08X}\":{{\"locked\":{},\"level\":{},\"open\":{},\"enabled\":{},\"loaded\":{},\"dead\":{},\"two\":{},\"face\":{},\"space\":\"{:08X}\",\"pos\":[{:.0f},{:.0f},{:.0f}],\"scale\":{},\"items\":{},\"npc\":{}}}", rj.empty() ? "" : ",", id,
				r->IsLocked() ? 1 : 0, static_cast<int>(r->GetLockLevel()), static_cast<int>(st), (r->IsDisabled() || r->IsDeleted()) ? 0 : 1, r->Is3DLoaded() ? 1 : 0,
				r->IsDead() ? 1 : 0, two ? (*two ? 1 : 0) : -1, pz ? pz->value : -1,
				// (the space it is in here: its worldspace, else its cell; scene unloaded-at-server compares it with the server's)
				r->GetWorldspace() ? r->GetWorldspace()->GetFormID() : (r->GetParentCell() ? r->GetParentCell()->GetFormID() : 0u), r->GetPositionX(), r->GetPositionY(), r->GetPositionZ(),
				// the drawn scale in hundredths (its 3D root's; the reference's when not loaded): a scene's `setscale` fixture is
				// checked by `expect` (sim-ragdoll-knock-scaled, batch-1120-1324: it did not take, and nothing said so). When the
				// reference's own scale and its 3D root's differ (batch-1123-0948: Bjorn's and Freya's Orgnar at 1.030 under a 1.287 root,
				// the host's 1.287 both), the reference's: the bone writes read it, so a scene judged at the root's scale would be wrong
				[&]() {
					const auto* r3 = r->Get3D();
					const float own = r->GetScale();
					const float drawn = (r3 && std::fabs(r3->world.scale - own) <= 0.01f * own) ? r3->world.scale : own;
					return static_cast<int>(std::lround(100.0f * drawn));
				}(),
				Items(r, items), npc);
			// (r610) also a ref the server tells a rotor face for with no puzzle script here (the oculory's armillary and hub: their
			// position is a script variable, server-rs story.rs oculory_face): the one presser reads the server's count (skill_sequence.py)
			const bool serverFace = quests::ToServer(id) && statepipe::LedgerValue(sk::net::state::Cls::kRotor, quests::ToServer(id)) > 0;
			if ((two || pz || serverFace) && !rj.empty() && rj.back() == '}') {
				// (r586) the server's word for a gate's isOpen (`stwo`) and a pillar's face (`sface`) as this game's ledger holds them (-1: none):
				// a pilot decides "solved" and its presses by the server's, not this game's own reading (leg 03, build 411)
				const auto sid = quests::ToServer(id);
				rj.insert(rj.size() - 1, std::format(",\"stwo\":{},\"sface\":{}", sid ? statepipe::LedgerValue(sk::net::state::Cls::kAct2, sid) : -1,
				                                      sid ? statepipe::LedgerValue(sk::net::state::Cls::kRotor, sid) : -1));
			}
		}
		for (auto id : quests) {
			auto* q = RE::TESForm::LookupByID<RE::TESQuest>(id);
			qj += std::format("{}\"{:08X}\":{}", qj.empty() ? "" : ",", id, q ? q->GetCurrentStageID() : -1);
			// the objectives this game's journal shows for the quest (displayed, completed, failed), for the objective-sync scene
			if (q) {
				std::string d, c, f;
				const auto  add = [](std::string& a_list, int a_index) { a_list += (a_list.empty() ? "" : ",") + std::to_string(a_index); };
				for (auto* o : q->objectives) {
					if (!o) {
						continue;
					}
					using S = RE::QUEST_OBJECTIVE_STATE;
					switch (o->state.get()) {
					case S::kDisplayed: add(d, o->index); break;
					case S::kCompleted:
					case S::kCompletedDisplayed: add(c, o->index); break;
					case S::kFailed:
					case S::kFailedDisplayed: add(f, o->index); break;
					default: break;
					}
				}
				oj += std::format("{}\"{:08X}\":{{\"d\":[{}],\"c\":[{}],\"f\":[{}]}}", oj.empty() ? "" : ",", id, d, c, f);
			}
		}
		for (const auto& [tag, id] : placed) {
			pj += std::format("{}\"{}\":\"{:08X}\"", pj.empty() ? "" : ",", Esc(tag.c_str()), id);
		}
		if (worn && player) {
			for (const auto& [obj, entry] : player->GetInventory([](RE::TESBoundObject& o) { return o.IsArmor(); })) {
				if (obj && entry.second && entry.second->IsWorn()) {
					wj += std::format("{}\"{:08X}\"", wj.empty() ? "" : ",", obj->GetFormID());
				}
			}
		}
		// the player's bounty in each hold (the crime factions): a scene that must not commit a crime reads these
		std::string cj;
		if (player) {
			for (const RE::FormID id : { 0x29DB0u, 0x28170u, 0x2816Fu, 0x2816Eu, 0x2816Du, 0x2816Cu, 0x2816Bu, 0x267EAu, 0x267E3u, 0x28848u, 0x28849u }) {
				if (const auto* f = RE::TESForm::LookupByID<RE::TESFaction>(id)) {
					if (const auto gold = player->GetCrimeGoldValue(f)) {
						cj += std::format("{}\"{:08X}\":{}", cj.empty() ? "" : ",", id, gold);
					}
				}
			}
		}
		const int sit = player ? static_cast<int>(player->AsActorState()->GetSitSleepState()) : -1;
		return std::format("{{\"events\":[{}],\"sit\":{},\"worn\":[{}],\"items\":{},\"refs\":{{{}}},\"quests\":{{{}}},\"objectives\":{{{}}},\"placed\":{{{}}},\"me\":{{\"cmb\":{},\"facts\":{}}},\"crime\":{{{}}},\"souls\":{},\"clock\":{},\"travel\":{},\"vote\":{},\"bodies\":{},\"words\":{}}}", events, sit, wj, Items(player, items), rj, qj, oj, pj, player && player->IsInCombat() ? 1 : 0, shieldkin::statepipe::InCombatByFacts() ? 1 : 0, cj,
			player ? static_cast<int>(std::lround(player->AsActorValueOwner()->GetActorValue(RE::ActorValue::kDragonSouls))) : -1, clock::Json(), travel::Json(), shieldkin::vote::Json(), shieldkin::avatars::SeatsJson(), gymwords::WordsJson());
	}

	void OnSaveGame()
	{
		// (round 519) the engine's save after a `!gym quicksave`: the engine's own report that the request became a save (the runner still
		// confirms by the new Quicksave file)
		const auto at = g_quicksaveAt.load();
		const auto now = NowMs();
		if (gymwords::SaveIsOurs(at, now)) {
			g_quicksaveAt.store(0);
			logger::info("gym: quicksave: the engine saves {} ms after the request (kSaveGame)", now - at);
		}
	}

	std::string LockpickJson()
	{
		auto* ui = RE::UI::GetSingleton();
		if (!ui || !ui->IsMenuOpen("Lockpicking Menu")) {
			return "null";
		}
		auto menu = ui->GetMenu<RE::LockpickingMenu>();
		if (!menu) {
			return "null";
		}
		const auto& d = menu->GetRuntimeData();
		const auto  target = RE::LockpickingMenu::GetTargetReference();
		// CommonLib's names are not the fields' (decompiled, docs/re/INTERACTION.md section 12; menu offset = 0x58 + the struct's): `unk0F8` +0x108 is the centre C,
		// `sweetSpotAngle` +0x10C the spot's size S, `partialPickAngle` +0x110 the partial range Q, `damagePickAngle` +0xF4 the turn's limit M, `pickBreakSeconds` +0xF8 the pick's durability.
		// (lockpick-novice b129dda4: "sweet" 14.6 / "partial" 20.7 at skill 25, 13.7 / 18.0 at skill 15: S and Q of the rule's index 1, the same centre for neither.)
		return std::format("{{\"pick\":{:.2f},\"lock\":{:.2f},\"centre\":{:.2f},\"spot\":{:.2f},\"partial\":{:.2f},\"limit\":{:.2f},\"durability\":{:.3f},\"broken\":{},\"difficulty\":{},\"target\":\"{:08X}\",\"animating\":{},\"crime\":{},\"cleared\":{}}}",
			d.pickAngle, d.lockAngle, d.unk0F8, d.sweetSpotAngle, d.partialPickAngle, d.damagePickAngle, d.pickBreakSeconds, d.numBrokenPicks, RE::LockpickingMenu::GetCurrentLockDifficulty(),
			target ? target->GetFormID() : 0u, d.animating ? 1 : 0, d.isLockpickingCrime ? 1 : 0, d.menuCleared ? 1 : 0);
	}
}
