#pragma once
// The engine's own furniture entry, for any actor (docs/re/FURNITURE.md): what the Sit procedure (SE 28180, +0x427430) does once it has
// its seat, and what the player's cell transition does to put the player back into the furniture it was in. No package, no AI pass: the
// entry starts in this frame. TESFurniture::Activate (+0x22BDB0) returns at once for any activator but the player, so an NPC activated
// into a seat (ActivateRef) is never seated by it; only its own AI's package could take the seat, by chance, while it is unrestrained
// (npc-place-inn batch-1125-0338: the host's and Bjorn's Orgnar, 40 activations of his counter 0006DEB4 over 80 s, never on it).
// Used for other players' bodies (Avatars.cpp) and the authority's NPCs (Npcs.cpp).

#include "Gates.h"
#include "PuppetSeat.h"

#include <format>
#include <string>

namespace shieldkin::furniture
{
	// (r1126) What the engine's entry left, read right around the call, for the log of one that did not end on its marker.
	struct Tried
	{
		int           sitBefore{ -1 }, sitAfter{ -1 };          // the sit state
		bool          queuedBefore{ false }, queuedAfter{ false };  // an idle request waits (middle-high +0x230): the entry asks for none then
		std::uint32_t furnitureIdle{ 0 }, lastIdle{ 0 };        // after the call: the process' furniture idle and the last one played
		std::uint32_t handle1E8{ 0 };                           // Actor +0x1E8 before it: a live handle here makes the sit change skip the seat (+0x6878D0)
		int           marker{ -1 };                             // the marker it was started on
		bool          interaction{ false }, mounted{ false };   // before it: ExtraInteraction (a vehicle or a horse), on a mount
	};
	inline void ReadQueue(RE::Actor* a_actor, int& a_sit, bool& a_queued)
	{
		const auto* proc = a_actor->GetActorRuntimeData().currentProcess;
		a_sit = static_cast<int>(a_actor->AsActorState()->GetSitSleepState());
		a_queued = proc && proc->middleHigh && proc->middleHigh->unk230 != nullptr;
	}

	// (r1126) The entry flags the marker's node gives (FURNITURE.md 6: 0x10000 front, 0x20000 behind, 0x40000 right, 0x80000 left), which a furniture
	// idle's IsFurnitureEntryType asks for: 0x14022B670 (3D, marker) -> the marker, 0x14022BBE0 (base, it, marker) -> the flags. Reads only.
	// (The idle tree itself is not asked after a refusal: IsFurnitureAnimType, 0x140603C40, reads the furniture the actor is IN, so it answers
	// no for anyone standing.)
	inline std::uint32_t EntryFlags(RE::TESObjectREFR* a_furn, int a_marker)
	{
		using Node_t = void* (*)(RE::NiAVObject*, std::uint32_t);
		using Flags_t = std::uint32_t (*)(RE::TESBoundObject*, void*, std::int32_t);
		if (!REL::Module::IsVR()) {
			return 0;  // (SkyrimVR 1.4.15's addresses)
		}
		static const REL::Relocation<Node_t>  node{ REL::Offset(0x22B670) };
		static const REL::Relocation<Flags_t> flags{ REL::Offset(0x22BBE0) };
		auto* root = a_furn->Get3D();
		void* m = root && a_marker >= 0 ? node(root, static_cast<std::uint32_t>(a_marker)) : nullptr;
		return m ? flags(a_furn->GetBaseObject(), m, a_marker) : 0u;
	}

	// (r1126) SeatInstantIdle (PuppetSeat.h): once, before the first entry
	inline void NameInstantIdles()
	{
		static bool s_done = false;
		if (s_done || !gates::Get().seatInstantIdle) {
			return;
		}
		s_done = true;
		for (const auto& p : puppetseat::kInstantIdles) {
			auto* instant = RE::TESForm::LookupByID<RE::TESIdleForm>(p.instant);
			auto* enter = RE::TESForm::LookupByID<RE::TESIdleForm>(p.enter);
			if (instant && enter && !enter->animEventName.empty()) {
				logger::info("npcs: the instant furniture idle {:08X} '{}' plays '{}': no animation set names its own (SeatInstantIdle)", p.instant,
					instant->animEventName.c_str(), enter->animEventName.c_str());
				instant->animEventName = enter->animEventName;
			}
		}
	}

	// (r1126) SeatQuickIdle (PuppetSeat.h): once, before the first entry
	inline void OpenOnlyEnterIdles()
	{
		static bool s_done = false;
		if (s_done || !gates::Get().seatQuickIdle) {
			return;
		}
		s_done = true;
		using Op = RE::CONDITION_ITEM_DATA::OpCode;
		for (const auto id : puppetseat::kOnlyEnterIdles) {
			auto* idle = RE::TESForm::LookupByID<RE::TESIdleForm>(id);
			for (auto* c = idle ? idle->conditions.head : nullptr; c; c = c->next) {
				auto& d = c->data;
				if (puppetseat::KeepsFromQuick(static_cast<std::uint16_t>(d.functionData.function.underlying()), d.flags.opCode == Op::kEqualTo, d.flags.global, d.comparisonValue.f)) {
					d.flags.opCode = Op::kGreaterThanOrEqualTo;
					logger::info("npcs: the furniture idle {:08X} '{}' answers for a quick entry too: its furniture has no instant idle (SeatQuickIdle)", id,
						idle->animEventName.c_str());
				}
			}
		}
	}

	// (r1126) SeatEndsRide (PuppetSeat.h): +0x6D96C0 is the engine's `SetVehicle(none)` for one actor: +0x60E0C0 with the null handle.
	inline void EndRide(RE::Actor* a_actor)
	{
		using End_t = void (*)(RE::Actor*);
		if (REL::Module::IsVR()) {  // (SkyrimVR 1.4.15's address)
			static const REL::Relocation<End_t> end{ REL::Offset(0x6D96C0) };
			end(a_actor);
		}
	}

	// The line of a start that ended off its marker (Enter's -2)
	inline std::string Why(RE::TESObjectREFR* a_furn, const Tried& a_t)
	{
		return std::format("entry started, not on the marker: {} (sit state {} before, {} after; an idle queued before: {}, after: {}; furniture idle {:08X}, last played {:08X}; "
						   "interaction {}, mounted {}, vehicle (+1E8) {:08X}; marker {}, entry flags {:X})",
			puppetseat::IdleAccepted(a_t.sitAfter) ? "its idle ACCEPTED, then the placing failed" : a_t.queuedBefore ? "REFUSED, another idle was queued" : "its idle REFUSED",
			a_t.sitBefore, a_t.sitAfter, a_t.queuedBefore, a_t.queuedAfter, a_t.furnitureIdle, a_t.lastIdle, a_t.interaction, a_t.mounted, a_t.handle1E8, a_t.marker, EntryFlags(a_furn, a_t.marker));
	}

	// Returns the marker entered; -1 when it could not start (no free marker, not a furniture, the actor not near enough to have its full
	// AI process), -2 when it started but the actor was not set on the marker. The handles are the caller's of this frame: nothing kept.
	// a_marker: the server's word (PuppetSeat.h MarkerWord), entered or refused (-1: another actor holds it here), never another one;
	// puppetseat::kPick: the engine's own pick, as before r1032.
	// a_tried: (r1126) what the call left, for Why; null: not asked.
	inline int Enter(RE::Actor* a_actor, RE::TESObjectREFR* a_furn, int a_marker, Tried* a_tried = nullptr)
	{
		// TESObjectREFR +0x2B7230 (SE 19768): picks the actor's marker on the furniture (the one it holds or is reserved for it, else the
		// lowest free one it may use; -1: none) and reserves it for the actor.
		using Reserve_t = std::int32_t (*)(RE::TESObjectREFR*, RE::Actor*, bool);
		// (r1032) TESObjectREFR +0x2B6BF0: marks marker `index` used by the actor (used, reservations ignored: the entry's own call, FURNITURE.md
		// 6). False: another actor uses it, nothing changed.
		using Use_t = bool (*)(RE::TESObjectREFR*, std::int32_t, RE::Actor*, bool, bool);
		// Actor +0x5DDE30 (SE 36334): the entry: the marker reserved, sit state 1 (5 for a bed) with the process' furniture handle, the
		// furniture approach and entry animation requested, then the actor set on the marker (+0x5DE260, SE 36336). True once on it.
		using Enter_t = bool (*)(RE::Actor*, RE::TESObjectREFR*, std::int32_t);
		if (!REL::Module::IsVR()) {
			return -1;  // (SkyrimVR 1.4.15's addresses, SE 19768 / 36334: no SE/AE ids yet, docs/design/flat-players.md)
		}
		static const REL::Relocation<Reserve_t> reserve{ REL::Offset(0x2B7230) };
		static const REL::Relocation<Use_t>     use{ REL::Offset(0x2B6BF0) };
		static const REL::Relocation<Enter_t>   enter{ REL::Offset(0x5DDE30) };
		if (!a_actor || !a_furn || a_furn->IsDisabled() || a_furn->IsDeleted() || !a_furn->Is3DLoaded() || !a_actor->Is3DLoaded()) {
			return -1;
		}
		auto* base = a_furn->GetBaseObject();
		auto* proc = a_actor->GetActorRuntimeData().currentProcess;
		if (!base || base->GetFormType() != RE::FormType::Furniture || !proc || !proc->middleHigh) {
			return -1;
		}
		const auto idx = a_marker < 0 ? reserve(a_furn, a_actor, true) : use(a_furn, a_marker, a_actor, true, true) ? a_marker : -1;
		if (idx < 0) {
			return -1;
		}
		NameInstantIdles();
		OpenOnlyEnterIdles();
		if (a_tried) {
			a_tried->marker = idx;
			ReadQueue(a_actor, a_tried->sitBefore, a_tried->queuedBefore);
			a_tried->handle1E8 = a_actor->GetActorRuntimeData().unk1E8;
			a_tried->interaction = a_actor->extraList.HasType<RE::ExtraInteraction>();
			a_tried->mounted = a_actor->IsOnMount();
		}
		const bool on = enter(a_actor, a_furn, idx);
		if (a_tried && !on) {
			ReadQueue(a_actor, a_tried->sitAfter, a_tried->queuedAfter);
			if (proc = a_actor->GetActorRuntimeData().currentProcess; proc && proc->middleHigh) {
				a_tried->furnitureIdle = proc->middleHigh->furnitureIdle ? proc->middleHigh->furnitureIdle->GetFormID() : 0;
				a_tried->lastIdle = proc->middleHigh->lastIdlePlayed ? proc->middleHigh->lastIdlePlayed->GetFormID() : 0;
			}
		}
		return on ? idx : -2;
	}

	// (r1032) The marker the actor's process has it on (AIProcess +0x688330: the middle-high process' +0x2E8); -1: no such process here.
	inline int MarkerOf(RE::Actor* a_actor)
	{
		using Marker_t = std::uint32_t (*)(RE::AIProcess*);
		if (!REL::Module::IsVR()) {
			return -1;  // (SkyrimVR 1.4.15's address: no SE/AE id yet, docs/design/flat-players.md; the check stands before the address)
		}
		static const REL::Relocation<Marker_t> marker{ REL::Offset(0x688330) };
		auto* proc = a_actor ? a_actor->GetActorRuntimeData().currentProcess : nullptr;
		return proc && proc->middleHigh ? static_cast<int>(marker(proc) & 0xFF) : -1;
	}
}
