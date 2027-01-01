#include "Gestures.h"
#include "Avatars.h"
#include "Gates.h"
#include "MainThread.h"
#include "Net.h"
#include "Npcs.h"
#include "Quests.h"
#include "ServerMadeRules.h"

#include "Spawns.h"
#include "Tune.h"

#include <atomic>
#include <cstdlib>
#include <format>

namespace shieldkin::gestures
{
	namespace
	{
		constexpr std::uint32_t kGrip = 2, kTrigger = 33;  // OpenVR button ids

		struct Hand
		{
			bool              trigger{ false }, grip{ false };
			float             held{ 0.0f };       // seconds the full gesture has been held
			bool              provoked{ false };  // once per hold
			float             calTimer{ 0.0f };
			std::atomic<bool> active{ false };
		};
		Hand g_hands[2];  // 0 left (secondary), 1 right (primary)

		int HandOf(RE::INPUT_DEVICE a_dev)
		{
			using D = RE::INPUT_DEVICE;
			if (a_dev == D::kVivePrimary || a_dev == D::kOculusPrimary || a_dev == D::kWMRPrimary) return 1;
			if (a_dev == D::kViveSecondary || a_dev == D::kOculusSecondary || a_dev == D::kWMRSecondary) return 0;
			return -1;
		}

		RE::NiPoint3 Column(const RE::NiMatrix3& m, int c) { return { m.entry[0][c], m.entry[1][c], m.entry[2][c] }; }

		// The NPC the back of the hand is aimed at, within range (nearest first), or nullptr.
		RE::Actor* AimedAt(const RE::NiPoint3& a_hand, const RE::NiPoint3& a_backOfHand, float a_range)
		{
			auto* lists = RE::ProcessLists::GetSingleton();
			auto* player = RE::PlayerCharacter::GetSingleton();
			RE::Actor* best = nullptr;
			float      bestDist = a_range;
			for (auto& h : lists ? lists->highActorHandles : decltype(lists->highActorHandles){}) {
				auto  ptr = h.get();
				auto* a = ptr.get();
				if (!a || a == player || a->IsDead() || !a->Is3DLoaded()) {
					continue;
				}
				if (a->GetFormID() >= 0xFF000000 && spawns::NetIdOf(a) == 0 && !RE::TESForm::LookupByID(a->GetFormID())) {
					continue;
				}
				auto       to = a->GetPosition() + RE::NiPoint3{ 0.0f, 0.0f, 90.0f } - a_hand;  // towards their chest
				const float d = to.Length();
				if (d > bestDist || d < 1.0f) {
					continue;
				}
				to = to / d;
				if (to.Dot(a_backOfHand) > 0.6f) {
					best = a;
					bestDist = d;
				}
			}
			return best;
		}

		void Provoke(RE::Actor* a_npc, int a_hand)
		{
			// (r1015, [Experimental] ProvokeTold) in a session the server runs every character: it is asked, and this engine starts nothing
			const auto wire = quests::ToServer(npcs::ListId(a_npc));
			switch (servermade::OnProvoke(gates::Get().provokeTold, net::MyId() != 0, avatars::IsBody(a_npc), wire)) {
			case servermade::Provoked::kAsk: {
				static std::uint32_t s_next = 0;
				const auto           n = ++s_next;
				sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, "shieldkin.coop", "provoke", std::format("{:08X} #{}", wire, n) };
				net::SendReliable(sk::net::Encode(m));
				logger::info("gestures: {} hand middle finger at {} ({:08X}): asked the server #{} (this engine starts no fight: ProvokeTold)", a_hand ? "right" : "left", a_npc->GetName(), wire, n);
				return;
			}
			case servermade::Provoked::kNobody:
				logger::info("gestures: middle finger at {:08X}: a player's body, or nobody the server knows: nothing", a_npc->GetFormID());
				return;
			case servermade::Provoked::kOwnEngine:
				break;
			}
			auto* player = RE::PlayerCharacter::GetSingleton();
			a_npc->GetActorRuntimeData().boolFlags.set(RE::Actor::BOOL_FLAGS::kAngryWithPlayer);
			a_npc->StartCombat(player);  // their combat AI decides: fight, or flee if they're timid
			RE::SendHUDMessage::ShowHUDMessage(std::format("{} takes offence", a_npc->GetName()).c_str());
			logger::info("gestures: {} hand middle finger provoked {} ({:08X})", a_hand ? "right" : "left", a_npc->GetName(), a_npc->GetFormID());
		}
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != "shieldkin.coop" || a_event.name != "provoked") {
			return;
		}
		logger::info("gestures: the server: provoked {}", a_event.payload);
		const auto id = static_cast<std::uint32_t>(std::strtoul(a_event.payload.c_str(), nullptr, 16));
		if (a_event.payload.ends_with(" 1")) {
			mainthread::Post("gestures.provoked", mainthread::Kind::kWorld, [id] {
				if (auto* npc = spawns::ActorOf(id)) {
					RE::SendHUDMessage::ShowHUDMessage(std::format("{} takes offence", npc->GetName()).c_str());
				}
			});
		}
	}

	void OnButton(const RE::ButtonEvent* a_event)
	{
		const int h = HandOf(a_event->GetDevice());
		if (h < 0) {
			return;
		}
		auto& hand = g_hands[h];
		if (a_event->GetIDCode() == kTrigger) {
			hand.trigger = a_event->IsPressed() && a_event->Value() > 0.6f;
		} else if (a_event->GetIDCode() == kGrip) {
			hand.grip = a_event->IsPressed();
		}
	}

	void Update(float a_delta)
	{
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* vr = player ? player->GetVRNodeData() : nullptr;
		auto* hmd = vr ? vr->UprightHmdNode.get() : nullptr;
		if (!hmd) {
			return;
		}
		const int   axis = std::clamp(static_cast<int>(tune::Get("gesture.palmAxis", 0.0f)), 0, 2);
		const float signRight = tune::Get("gesture.palmSign", -1.0f);
		const float hold = tune::Get("gesture.holdSeconds", 1.0f);
		const float range = tune::Get("gesture.range", 140.0f);  // ~2 m
		for (int h = 0; h < 2; ++h) {
			auto& hand = g_hands[h];
			auto* wand = h ? vr->RightWandNode.get() : vr->LeftWandNode.get();
			const bool fingerPose = hand.trigger && !hand.grip;
			bool       full = false;
			RE::NiPoint3 palm{}, handPos{};
			if (wand && fingerPose) {
				handPos = wand->world.translate;
				palm = Column(wand->world.rotate, axis) * (h ? signRight : -signRight);
				auto       toFace = hmd->world.translate - handPos;
				const float dist = toFace.Length();
				toFace = dist > 0.0f ? toFace / dist : toFace;
				const bool raised = handPos.z > hmd->world.translate.z - 30.0f && dist < 95.0f;  // up by the face, arm's length
				full = raised && palm.Dot(toFace) > 0.5f;
				if ((hand.calTimer += a_delta) > 0.5f) {  // calibration aid while the finger pose is held
					hand.calTimer = 0.0f;
					const auto c0 = Column(wand->world.rotate, 0), c1 = Column(wand->world.rotate, 1), c2 = Column(wand->world.rotate, 2);
					logger::info("gesture-cal: {} hand raised={} dist={:.0f} face-dot x={:+.2f} y={:+.2f} z={:+.2f} -> {}", h ? "right" : "left", raised, dist,
						c0.Dot(toFace), c1.Dot(toFace), c2.Dot(toFace), full ? "GESTURE" : "-");
				}
			}
			hand.active = full;
			if (!full) {
				hand.held = 0.0f;
				hand.provoked = false;
				continue;
			}
			hand.held += a_delta;
			if (hand.held >= hold && !hand.provoked) {
				hand.provoked = true;  // once per hold, whether or not anyone was in range
				if (auto* npc = AimedAt(handPos, palm * -1.0f, range)) {
					Provoke(npc, h);
				}
			}
		}
	}

	void OffendAhead()
	{
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* vr = player ? player->GetVRNodeData() : nullptr;
		auto* hmd = vr ? vr->UprightHmdNode.get() : nullptr;
		if (!hmd) {
			return;
		}
		const auto fwd = Column(hmd->world.rotate, 1);  // HMD looks along +Y
		if (auto* npc = AimedAt(hmd->world.translate, fwd, tune::Get("gesture.range", 140.0f) * 3.0f)) {
			Provoke(npc, 1);
		} else {
			logger::info("gestures: !offend - nobody in front");
		}
	}

	void OffendId(std::uint32_t a_serverId)
	{
		if (auto* npc = spawns::ActorOf(a_serverId)) {
			Provoke(npc, 1);
		} else {
			logger::info("gestures: !offend {:08X}: not here", a_serverId);
		}
	}

	std::array<std::uint8_t, 10> Fingers()
	{
		std::array<std::uint8_t, 10> f;
		for (int h = 0; h < 2; ++h) {
			// thumb, index, middle, ring, pinky
			const std::array<std::uint8_t, 5> relaxed{ 60, 70, 80, 90, 100 }, flip{ 230, 255, 0, 255, 255 };
			const auto& pose = g_hands[h].active ? flip : relaxed;
			std::copy(pose.begin(), pose.end(), f.begin() + h * 5);
		}
		return f;
	}
}
