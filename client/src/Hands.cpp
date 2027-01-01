#include "Hands.h"

#include "sk/ik/Fingers.h"
#include "sk/ik/TwoBone.h"

#include "Tune.h"

#include <array>
#include <atomic>
#include <map>
#include <mutex>

namespace shieldkin::hands
{
	namespace
	{
		struct Targets
		{
			RE::NiPoint3                  left, right;
			std::array<std::uint8_t, 10> fingers{};  // curl 0..255: L thumb..pinky, R thumb..pinky
		};

		void          RecomputeWorld(RE::NiAVObject* a_node);  // below
		void          RotateWorld(RE::NiAVObject* a_bone, const RE::NiMatrix3& a_delta);
		sk::ik::V3    ToV(const RE::NiPoint3& p);
		RE::NiMatrix3 ToNi(const sk::ik::M3& m);

		// Finger chains: thumb 0, index 1, middle 2, ring 3, pinky 4; three joints each.
		std::string FingerBone(bool a_right, int a_finger, int a_joint)
		{
			const char s = a_right ? 'R' : 'L';
			return std::format("NPC {} Finger{}{} [{}F{}{}]", s, a_finger, a_joint, s, a_finger, a_joint);
		}

		// Curl each finger joint towards the palm about the knuckle line (sk::ik::CurlRotation,
		// unit-tested), from the live hand geometry: no skeleton axis convention to guess.
		// Rest (bind/animated-at-first-sight) local rotation per finger bone, so posing is absolute:
		// the world update runs several times a frame and idle animations may not drive fingers, so
		// relative curls would accumulate.
		// Keyed by (body, hand, finger, joint), not by the bone's pointer: a body's 3D is remade when it is despawned and
		// spawned again (avatars.away), and a freed bone's address comes back as another object's. Guarded with the rest of
		// the per-body state by g_applyLock (ApplyNow): the scene graph's world-update hooks run on several job threads at
		// once, and two of them inserting into one std::map left a looped tree that a lookup span in forever (m8h: Bjorn's
		// game thread stuck in std::less<NiAVObject*> under ApplyNow -> PoseFingers, 06:01:48, hang reports every 30 s).
		std::map<std::uint64_t, RE::NiMatrix3> g_fingerRest;
		std::uint64_t RestKey(RE::FormID a_body, bool a_right, int a_f, int a_j) { return (std::uint64_t(a_body) << 8) | (a_right ? 0x80u : 0u) | (a_f << 2) | a_j; }
		RE::FormID g_posing = 0;  // the body PoseFingers is called for (set by ApplyNow under g_applyLock)

		void PoseFingers(RE::NiAVObject* a_root3D, bool a_right, const std::uint8_t* a_curls)
		{
			for (int f = 0; f < 5 && tune::Get("hands.fingerReset", 1.0f) != 0.0f; ++f) {  // reset to rest first
				for (int j = 0; j < 3; ++j) {
					if (auto* b = a_root3D->GetObjectByName(FingerBone(a_right, f, j))) {
						auto [it, fresh] = g_fingerRest.try_emplace(RestKey(g_posing, a_right, f, j), b->local.rotate);
						b->local.rotate = it->second;
						RecomputeWorld(b);
					}
				}
			}
			auto* indexBase = a_root3D->GetObjectByName(FingerBone(a_right, 1, 0));
			auto* pinkyBase = a_root3D->GetObjectByName(FingerBone(a_right, 4, 0));
			auto* thumbBase = a_root3D->GetObjectByName(FingerBone(a_right, 0, 0));
			if (!indexBase || !pinkyBase || !thumbBase) {
				return;
			}
			const sk::ik::V3 ib = ToV(indexBase->world.translate), pb = ToV(pinkyBase->world.translate), tb = ToV(thumbBase->world.translate);
			for (int f = 0; f < 5; ++f) {
				const float curl = a_curls[f] / 255.0f;
				RE::NiAVObject* joints[3]{};
				for (int j = 0; j < 3; ++j) {
					joints[j] = a_root3D->GetObjectByName(FingerBone(a_right, f, j));
				}
				for (int j = 0; j < 3; ++j) {
					if (!joints[j]) {
						continue;
					}
					// Joint direction: towards the next joint (the last joint continues its parent's line).
					RE::NiPoint3 dir = j < 2 && joints[j + 1] ? joints[j + 1]->world.translate - joints[j]->world.translate :
					                   (j > 0 && joints[j - 1] ? joints[j]->world.translate - joints[j - 1]->world.translate : RE::NiPoint3{});
					if (dir.Length() < 1e-3f) {
						continue;
					}
					const float angle = curl * (f == 0 ? 0.5f : 1.25f) * tune::Get("hands.curlScale", 1.0f);  // thumb bends less
					RotateWorld(joints[j], ToNi(sk::ik::CurlRotation(ib, pb, tb, ToV(dir), angle)));
					for (int k = j; k < 3; ++k) {  // this joint and the ones below it
						if (joints[k]) {
							RecomputeWorld(joints[k]);
						}
					}
				}
			}
		}

		// Guarded: targets and solves may come from different engine threads in future hook points.
		std::mutex                       g_lock;
		std::map<RE::FormID, Targets>    g_targets;
		std::atomic<std::uint32_t>       g_solved{ 0 };
		std::atomic<float>               g_err{ 0.0f };  // right hand distance to target after solve
		// Between-frame drift: where the bones are at the start of our next update vs where we left them.
		struct Left
		{
			RE::NiPoint3 fore, hand;
			bool         valid{ false };
		};
		std::map<RE::FormID, Left> g_left;
		std::mutex                 g_applyLock;  // ApplyNow's per-body state (g_left, g_fingerRest, the drift sums), any thread

		void ForgetBody(RE::FormID a_body)  // (caller holds g_applyLock)
		{
			g_left.erase(a_body);
			std::erase_if(g_fingerRest, [&](auto& kv) { return (kv.first >> 8) == a_body; });
		}
		double g_foreDrift = 0.0, g_handDrift = 0.0, g_lenErr = 0.0;
		std::uint32_t g_driftN = 0;

		struct Arm
		{
			const char*                upper;
			const char*                fore;
			const char*                hand;
			float                      side;  // +1 right, -1 left
			std::array<const char*, 9> chain;  // every bone below the upper arm, parent-first
		};
		// Twist bones are skinned too: they must follow, or the sleeve stretches. (The VR NiNode child
		// array doesn't reliably list them, so the chain is explicit.)
		constexpr Arm kRight{ "NPC R UpperArm [RUar]", "NPC R Forearm [RLar]", "NPC R Hand [RHnd]", 1.0f,
			{ "NPC R UpperArm [RUar]", "NPC R UpperarmTwist1 [RUt1]", "NPC R UpperarmTwist2 [RUt2]", "NPC R Forearm [RLar]",
				"NPC R ForearmTwist1 [RLt1]", "NPC R ForearmTwist2 [RLt2]", "NPC R Hand [RHnd]", "NPC R MagicNode [RMag]", "WEAPON" } };
		constexpr Arm kLeft{ "NPC L UpperArm [LUar]", "NPC L Forearm [LLar]", "NPC L Hand [LHnd]", -1.0f,
			{ "NPC L UpperArm [LUar]", "NPC L UpperarmTwist1 [LUt1]", "NPC L UpperarmTwist2 [LUt2]", "NPC L Forearm [LLar]",
				"NPC L ForearmTwist1 [LLt1]", "NPC L ForearmTwist2 [LLt2]", "NPC L Hand [LHnd]", "NPC L MagicNode [LMag]", "SHIELD" } };

		sk::ik::V3 ToV(const RE::NiPoint3& p) { return { p.x, p.y, p.z }; }

		RE::NiMatrix3 ToNi(const sk::ik::M3& m)
		{
			RE::NiMatrix3 r;
			for (int i = 0; i < 3; ++i) {
				for (int j = 0; j < 3; ++j) {
					r.entry[i][j] = m.m[i][j];
				}
			}
			return r;
		}

		// world = parent.world * local
		void RecomputeWorld(RE::NiAVObject* a_node)
		{
			if (auto* parent = a_node->parent) {
				a_node->world.rotate = parent->world.rotate * a_node->local.rotate;
				a_node->world.translate = parent->world.translate + parent->world.rotate * (a_node->local.translate * parent->world.scale);
				a_node->world.scale = parent->world.scale * a_node->local.scale;
			}
		}

		// Recomputes the whole arm chain, parent-first, after a local rotation changed.
		void RecomputeArm(RE::NiAVObject* a_root3D, const Arm& a_arm)
		{
			for (const char* name : a_arm.chain) {
				if (auto* bone = a_root3D->GetObjectByName(name)) {
					RecomputeWorld(bone);
				}
			}
		}

		// Applies a world-space rotation delta to a bone (its local rotation); caller recomputes the chain.
		void RotateWorld(RE::NiAVObject* a_bone, const RE::NiMatrix3& a_delta)
		{
			const RE::NiMatrix3 world = a_delta * a_bone->world.rotate;
			a_bone->local.rotate = a_bone->parent ? a_bone->parent->world.rotate.Transpose() * world : world;
		}

		// Two-bone IK (sk::ik, unit-tested): hand reaches a_target, elbow bends down/back/outwards.
		void SolveArm(RE::NiAVObject* a_root3D, const Arm& a_arm, const RE::NiPoint3& a_target, float a_yaw)
		{
			auto* upper = a_root3D->GetObjectByName(a_arm.upper);
			auto* fore = a_root3D->GetObjectByName(a_arm.fore);
			auto* hand = a_root3D->GetObjectByName(a_arm.hand);
			if (!upper || !fore || !hand) {
				return;
			}
			const sk::ik::V3 right{ std::cos(a_yaw), -std::sin(a_yaw), 0.0f };
			const sk::ik::V3 fwd{ std::sin(a_yaw), std::cos(a_yaw), 0.0f };
			const sk::ik::V3 pole = right * (0.5f * a_arm.side) - fwd * 0.3f + sk::ik::V3{ 0.0f, 0.0f, -1.0f };
			const auto       sol = sk::ik::SolveTwoBone(ToV(upper->world.translate), ToV(fore->world.translate),
				  ToV(hand->world.translate), ToV(a_target), pole);
			if (!sol.ok) {
				return;
			}
			RotateWorld(upper, ToNi(sol.upper));
			RecomputeArm(a_root3D, a_arm);
			RotateWorld(fore, ToNi(sol.fore));
			RecomputeArm(a_root3D, a_arm);
		}
	}

	namespace
	{
		// Replica bodies' 3D roots -> actor, so the scene-graph hook can find them cheaply.
		std::mutex                                g_rootLock;
		std::map<RE::NiAVObject*, RE::FormID>     g_roots;
		std::array<std::atomic<std::uint32_t>, 3> g_passCalls{};  // downward / selected / rigid, for our roots

		template <int Variant>
		struct DownwardPassHook
		{
			static void thunk(RE::NiNode* a_this, RE::NiUpdateData& a_data, std::uint32_t a_arg2)
			{
				func(a_this, a_data, a_arg2);
				RE::FormID id = 0;
				{
					std::scoped_lock l(g_rootLock);
					if (g_roots.empty()) {
						return;
					}
					auto it = g_roots.find(a_this);
					if (it == g_roots.end()) {
						return;
					}
					id = it->second;
				}
				++g_passCalls[Variant];
				if (tune::Get("hands.mode", 2.0f) == 2.0f) {
					if (auto* actor = RE::TESForm::LookupByID<RE::Actor>(id)) {
						ApplyNow(actor);  // after the engine animated the bones and computed world transforms
					}
				}
			}
			static inline REL::Relocation<decltype(thunk)> func;
		};
	}

	void Install()
	{
		REL::Relocation<std::uintptr_t> vtbl{ RE::VTABLE_BSFadeNode[0] };
		const std::size_t               base = REL::Module::IsVR() ? 0x2D : 0x2C;
		DownwardPassHook<0>::func = vtbl.write_vfunc(base + 0, DownwardPassHook<0>::thunk);
		DownwardPassHook<1>::func = vtbl.write_vfunc(base + 1, DownwardPassHook<1>::thunk);
		DownwardPassHook<2>::func = vtbl.write_vfunc(base + 2, DownwardPassHook<2>::thunk);
		logger::info("hands: BSFadeNode world-update hooks installed (slots 0x{:X}..0x{:X})", base, base + 2);
	}

	void Track(RE::Actor* a_body)
	{
		auto* root = a_body->Get3D();
		std::scoped_lock l(g_rootLock);
		const auto n = std::erase_if(g_roots, [&](auto& kv) { return kv.second == a_body->GetFormID() && kv.first != root; });
		if (n) {  // (a new 3D: its bones' rest pose is learned again)
			std::scoped_lock a(g_applyLock);
			ForgetBody(a_body->GetFormID());
		}
		if (root) {
			g_roots[root] = a_body->GetFormID();
		}
	}

	std::string PassCounts()
	{
		return std::format("downward={} selected={} rigid={}", g_passCalls[0].exchange(0), g_passCalls[1].exchange(0), g_passCalls[2].exchange(0));
	}

	namespace
	{
		bool IsFlip(const std::uint8_t* c) { return c[2] < 64 && c[1] > 192 && c[3] > 192 && c[4] > 192; }

		// Gesture wrist: fingers straight up, palm to the body (back of the hand to whoever's watching).
		void OrientForFlip(RE::NiAVObject* a_root3D, const Arm& a_arm, bool a_right, float a_yaw)
		{
			auto* hand = a_root3D->GetObjectByName(a_arm.hand);
			auto* index = a_root3D->GetObjectByName(FingerBone(a_right, 1, 0));
			auto* middle = a_root3D->GetObjectByName(FingerBone(a_right, 2, 0));
			auto* pinky = a_root3D->GetObjectByName(FingerBone(a_right, 4, 0));
			auto* thumb = a_root3D->GetObjectByName(FingerBone(a_right, 0, 0));
			if (!hand || !index || !middle || !pinky || !thumb) {
				return;
			}
			const sk::ik::V3 f = (ToV(middle->world.translate) - ToV(hand->world.translate)).Unit();
			const sk::ik::V3 k = ToV(pinky->world.translate) - ToV(index->world.translate);
			sk::ik::V3       palm = ToV(thumb->world.translate) - ToV(index->world.translate);
			palm = (palm - f * palm.Dot(f)).Unit();
			(void)k;
			const sk::ik::V3 fwd{ std::sin(a_yaw), std::cos(a_yaw), 0.0f };
			const sk::ik::M3 r = sk::ik::AlignFrame(f, palm, { 0.0f, 0.0f, 1.0f }, fwd * -1.0f);
			RotateWorld(hand, ToNi(r));
			// Spread the wrist roll along the forearm (twist bones carry the skin near the wrist):
			// rolling only the hand wrings the skin into a "candy wrapper".
			if (auto* fore = a_root3D->GetObjectByName(a_arm.fore)) {
				const sk::ik::V3 axis = ToV(hand->world.translate) - ToV(fore->world.translate);
				const float      twist = sk::ik::TwistAngle(r, axis);
				const char*      twists[2] = { a_arm.chain[4], a_arm.chain[5] };  // ForearmTwist1, ForearmTwist2
				for (int i = 0; i < 2; ++i) {
					if (auto* tb = a_root3D->GetObjectByName(twists[i])) {
						RotateWorld(tb, ToNi(sk::ik::AxisAngle(axis, twist * (i + 1) / 3.0f)));
					}
				}
			}
			RecomputeArm(a_root3D, a_arm);
		}
	}

	void ApplyNow(RE::Actor* a_body)
	{
		std::scoped_lock pose(g_applyLock);
		g_posing = a_body->GetFormID();
		Targets t;
		{
			std::scoped_lock l(g_lock);
			auto             it = g_targets.find(a_body->GetFormID());
			if (it == g_targets.end()) {
				return;
			}
			t = it->second;
		}
		if (auto* root = a_body->Get3D()) {
			auto* fore = root->GetObjectByName(kRight.fore);
			auto* hand = root->GetObjectByName(kRight.hand);
			if (fore && hand) {
				auto& left = g_left[a_body->GetFormID()];
				if (left.valid) {
					g_foreDrift += (fore->world.translate - left.fore).Length();
					g_handDrift += (hand->world.translate - left.hand).Length();
					g_lenErr += std::fabs((hand->world.translate - fore->world.translate).Length() - hand->local.translate.Length() * fore->world.scale);
					++g_driftN;
				}
			}
			SolveArm(root, kRight, t.right, a_body->GetAngleZ());
			SolveArm(root, kLeft, t.left, a_body->GetAngleZ());
			if (tune::Get("hands.fingers", 1.0f) != 0.0f) {
				const bool orient = tune::Get("hands.orient", 0.0f) != 0.0f;
				if (orient && IsFlip(t.fingers.data())) {
					OrientForFlip(root, kLeft, false, a_body->GetAngleZ());
				}
				if (orient && IsFlip(t.fingers.data() + 5)) {
					OrientForFlip(root, kRight, true, a_body->GetAngleZ());
				}
				PoseFingers(root, false, t.fingers.data());
				PoseFingers(root, true, t.fingers.data() + 5);
			}
			if (hand) {
				g_err = (hand->world.translate - t.right).Length();
				++g_solved;
				g_left[a_body->GetFormID()] = { fore->world.translate, hand->world.translate, true };
			}
		}
	}

	void SetTargets(RE::FormID a_body, const RE::NiPoint3& a_left, const RE::NiPoint3& a_right, const std::array<std::uint8_t, 10>& a_fingers)
	{
		std::scoped_lock l(g_lock);
		g_targets[a_body] = { a_left, a_right, a_fingers };
		static std::uint32_t n = 0;
		if (++n % 450 == 0) {  // ~5 s
			const double n = (std::max)(1u, g_driftN);
			logger::info("hands: mode {} | {} solves, error after solve {:.1f}; next-update drift: forearm {:.2f}, hand {:.2f}, wrist length err {:.2f} | passes: {}",
				tune::Get("hands.mode", 2.0f), g_solved.exchange(0), g_err.load(), g_foreDrift / n, g_handDrift / n, g_lenErr / n, PassCounts());
			g_foreDrift = g_handDrift = g_lenErr = 0.0;
			g_driftN = 0;
		}
	}

	void Clear(RE::FormID a_body)
	{
		{
			std::scoped_lock l(g_lock);
			g_targets.erase(a_body);
		}
		{
			std::scoped_lock l(g_rootLock);
			std::erase_if(g_roots, [&](auto& kv) { return kv.second == a_body; });
		}
		std::scoped_lock a(g_applyLock);
		ForgetBody(a_body);
	}
}
