#pragma once
// Ragdoll stage 5 (docs/design/ragdoll.md "In the entry"): the flinch. A hit visibly moves the struck body part: a small
// rotation of the struck bone (and half of it on its parent) away from the blow, which rises and dies away in a fraction of
// a second. Local and cosmetic only: it is a turn of bone locals in the pose the engine hands the node write (the same place
// BoneWrite writes), never the actor, its capsule, its root or its ragdoll, so no state anyone else observes changes and the
// server never hears of it. Engine-free (client/test/flinch_test.cpp).
//
// Not an engine rule (Skyrim has no flinch beyond its stagger and recoil clips): its sizes are design values. The shape is
// a critically damped kick: angle(t) = A (t / T) e^(1 - t / T), peak A at t = T, 0 at t = 0, and exactly 0 from kEnd on.
// A scales with the blow: the weapon's class (dagger .. two-handed, bow, unarmed) times 1.6 for a power attack, all hits on
// a bone added up, capped at kMaxDeg.

#include "BoneWriteRules.h"

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <vector>

namespace shieldkin::brawl::flinch
{
	inline constexpr float kRise = 0.06f;    // T: seconds to the peak
	inline constexpr float kEnd = 0.5f;      // seconds: from here the kick is exactly 0 (and dropped)
	inline constexpr float kMaxDeg = 18.0f;  // the most any bone turns, all kicks on it together
	inline constexpr float kParentShare = 0.5f;
	inline constexpr float kPowerMult = 1.6f;

	enum class Weapon : std::uint8_t
	{
		kUnarmed,
		kDagger,
		kOneHand,  // swords, axes, maces
		kTwoHand,  // greatswords, battleaxes, warhammers
		kBow,      // an arrow or bolt
		kSpell,
	};

	// the peak (degrees) for one blow
	inline float PeakDeg(Weapon a_w, bool a_power)
	{
		float a = 0.0f;
		switch (a_w) {
		case Weapon::kUnarmed: a = 5.0f; break;
		case Weapon::kDagger: a = 4.0f; break;
		case Weapon::kOneHand: a = 7.0f; break;
		case Weapon::kTwoHand: a = 10.0f; break;
		case Weapon::kBow: a = 6.0f; break;
		case Weapon::kSpell: a = 4.0f; break;
		}
		return (std::min)(kMaxDeg, a * (a_power ? kPowerMult : 1.0f));
	}

	// The server's Rock (sk-sim impact::rock, event 20; Sim.cpp effect 17): the one source of a server-run actor's flinch in
	// every game. Its size is the struck body's level speed change `point_dv` (m/s), the same number on every screen:
	// kRockDegPerMs degrees per m/s (a shove's ~0.8 m/s at the chest: ~6 deg; a punch's snap of the head ~2 m/s: ~16), at
	// least kRockMinDeg for any blow that landed (an arrow's 0.05 m/s still shows), capped at kMaxDeg.
	inline constexpr float kRockDegPerMs = 8.0f;
	inline constexpr float kRockMinDeg = 2.0f;
	inline float RockPeakDeg(float a_pointDv)
	{
		if (!(a_pointDv > 0.0f)) {
			return 0.0f;
		}
		return (std::min)(kMaxDeg, (std::max)(kRockMinDeg, a_pointDv * kRockDegPerMs));
	}
	// The engine's stagger graph variables for a Rock with a recovery step: `staggerMagnitude` the step's share of the longest
	// step (sk-sim STAGGER_STEP_MAX 0.6 m), `staggerDirection` where the blow came from relative to the actor's facing, in turns
	// [0, 1) (0: from in front; the engine's convention, as Sim.cpp's stagger effect 12). A step under 1 cm plays no clip.
	inline constexpr float kStaggerStepMax = 0.6f;
	inline constexpr float kStaggerMinStep = 0.01f;
	inline float StaggerMagnitude(float a_step) { return a_step < kStaggerMinStep ? 0.0f : (std::min)(1.0f, a_step / kStaggerStepMax); }
	inline float StaggerDirection(float a_bearing, float a_facing)
	{
		// the blow comes from the opposite of where the lurch travels
		float t = (a_bearing + 3.14159265f - a_facing) / 6.28318531f;
		t -= std::floor(t);
		return t >= 1.0f ? 0.0f : t;
	}

	// the kick's shape: 0 at 0, 1 at kRise, 0 from kEnd
	inline float Shape(float a_t)
	{
		if (!(a_t > 0.0f) || a_t >= kEnd) {
			return 0.0f;
		}
		const float x = a_t / kRise;
		return x * std::exp(1.0f - x);
	}

	struct V3
	{
		float x, y, z;
	};

	// The Rock's lurch (Skyrim's heading, radians: 0 north (+Y), clockwise) as a level unit vector: the blow's direction the
	// struck bone tips along (Axis(o, o, dir)), the same in every game whatever each game sees of the attacker.
	inline V3    HeadingDir(float a_bearing) { return { std::sin(a_bearing), std::cos(a_bearing), 0.0f }; }
	inline V3    Cross(V3 a, V3 b) { return { a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x }; }
	inline float Len(V3 a) { return std::sqrt(a.x * a.x + a.y * a.y + a.z * a.z); }

	// The axis the struck bone turns about (world, unit): the one that moves the hit point along the blow, cross(hit point -
	// bone origin, blow direction); when the hit is on the bone's origin or along the blow, about the axis that tips the bone
	// along the blow from upright (cross(up, blow)); {0,0,0} for a blow with no direction.
	inline V3 Axis(V3 a_boneOrigin, V3 a_hitPoint, V3 a_blowDir)
	{
		const V3 r{ a_hitPoint.x - a_boneOrigin.x, a_hitPoint.y - a_boneOrigin.y, a_hitPoint.z - a_boneOrigin.z };
		V3       ax = Cross(r, a_blowDir);
		float    l = Len(ax);
		if (l < 1e-3f * (std::max)(1.0f, Len(r)) * (std::max)(1e-6f, Len(a_blowDir))) {
			ax = Cross(V3{ 0.0f, 0.0f, 1.0f }, a_blowDir);
			l = Len(ax);
		}
		if (l < 1e-9f) {
			return { 0.0f, 0.0f, 0.0f };
		}
		return { ax.x / l, ax.y / l, ax.z / l };
	}

	struct Kick
	{
		int   bone = -1;  // the struck bone (its index in the animation skeleton)
		int   parent = -1;
		V3    axis{};     // world, unit
		float peakDeg = 0.0f;
		float age = 0.0f;  // seconds since the blow
	};

	// One bone's turn now: an axis (world, unit) and an angle (degrees, >= 0).
	struct Turn
	{
		int   bone = -1;
		V3    axis{};
		float deg = 0.0f;
	};

	// Every flinch on one actor. Root bones (the skeleton's root and the bone the actor's place follows) never turn.
	class Actor
	{
	public:
		// a blow on `a_bone` (whose parent is `a_parent`; -1: none); `a_root` says the bone is a root (never turned)
		void Hit(int a_bone, int a_parent, bool a_root, V3 a_axis, float a_peakDeg)
		{
			if (a_bone < 0 || a_root || !(a_peakDeg > 0.0f) || Len(a_axis) < 0.5f) {
				return;
			}
			if (kicks_.size() >= kMaxKicks) {
				kicks_.erase(kicks_.begin());
			}
			kicks_.push_back(Kick{ a_bone, a_parent, a_axis, (std::min)(kMaxDeg, a_peakDeg), 0.0f });
		}

		// advance by `a_dt` seconds; drops what has ended
		void Advance(float a_dt)
		{
			for (auto& k : kicks_) {
				k.age += (std::max)(0.0f, a_dt);
			}
			std::erase_if(kicks_, [](const Kick& k) { return k.age >= kEnd; });
		}

		bool Idle() const { return kicks_.empty(); }

		// the turns to apply now: per bone, the kicks on it (the struck bone's full, its parent's kParentShare) summed as
		// axis * angle vectors, capped at kMaxDeg; bones whose turn is 0 are left out
		std::vector<Turn> Turns() const
		{
			std::vector<Turn> out;
			auto              add = [&](int a_bone, V3 a_axis, float a_deg) {
                if (a_bone < 0 || !(a_deg > 0.0f)) {
                    return;
                }
                for (auto& t : out) {
                    if (t.bone == a_bone) {
                        t.axis = { t.axis.x + a_axis.x * a_deg, t.axis.y + a_axis.y * a_deg, t.axis.z + a_axis.z * a_deg };
                        return;
                    }
                }
                out.push_back(Turn{ a_bone, { a_axis.x * a_deg, a_axis.y * a_deg, a_axis.z * a_deg }, 0.0f });
			};
			for (const auto& k : kicks_) {
				const float d = k.peakDeg * Shape(k.age);
				add(k.bone, k.axis, d);
				add(k.parent, k.axis, d * kParentShare);
			}
			std::vector<Turn> res;
			for (auto& t : out) {
				const float l = Len(t.axis);
				if (l < 1e-6f) {
					continue;
				}
				res.push_back(Turn{ t.bone, { t.axis.x / l, t.axis.y / l, t.axis.z / l }, (std::min)(kMaxDeg, l) });
			}
			return res;
		}

	private:
		static constexpr std::size_t kMaxKicks = 8;
		std::vector<Kick>            kicks_;
	};

	// a rotation of `a_deg` degrees about the unit axis `a_axis`
	inline bonewrite::M3 AxisAngle(V3 a_axis, float a_deg)
	{
		const float h = a_deg * 0.00872664626f;  // half the angle, radians
		const float s = std::sin(h);
		const float q[4]{ a_axis.x * s, a_axis.y * s, a_axis.z * s, std::cos(h) };
		return bonewrite::FromQuat(q);
	}

	// Turn the bones of `a_pose` (the animation skeleton's locals, parent space, as the node write gets them; `a_count` bones,
	// `a_parents` the skeleton's parent table, `a_worldFromModel` the graph's) by `a_turns`: each turned bone's WORLD rotation
	// becomes R(axis, deg) times what it was, about its own origin (only its local rotation changes: its place, its scale and
	// every translation stay; the bones below it follow). Turns are applied in bone order (a parent's first). Returns how
	// many bones it turned (a bone out of range is skipped).
	inline int ApplyTurns(bonewrite::Qs* a_pose, int a_count, const std::int16_t* a_parents, int a_nParents, const bonewrite::Qs& a_worldFromModel, std::vector<Turn> a_turns)
	{
		using namespace bonewrite;
		if (!a_pose || a_count <= 0 || !a_parents || a_nParents < a_count || a_turns.empty()) {
			return 0;
		}
		std::sort(a_turns.begin(), a_turns.end(), [](const Turn& x, const Turn& y) { return x.bone < y.bone; });
		std::vector<M3>   rot(static_cast<std::size_t>(a_count));
		std::vector<char> known(static_cast<std::size_t>(a_count), 0);
		const M3          wr = FromQuat(a_worldFromModel.q);
		auto              rotOf = [&](int b, auto& self) -> const M3& {
            if (!known[b]) {
                const int p = a_parents[b];
                rot[b] = Mul((p >= 0 && p < b) ? self(p, self) : wr, FromQuat(a_pose[b].q));
                known[b] = 1;
            }
            return rot[b];
		};
		int done = 0;
		for (const auto& t : a_turns) {
			const int b = t.bone;
			if (b < 0 || b >= a_count || !(t.deg > 0.0f)) {
				continue;
			}
			const int p = a_parents[b];
			const M3  pr = (p >= 0 && p < b) ? rotOf(p, rotOf) : wr;
			// the world axis in the parent's frame: L' = R(P^T axis) L, so P L' = R(axis) P L
			const float aw[3]{ t.axis.x, t.axis.y, t.axis.z };
			float       ap[3];
			MulV(Tr(pr), aw, ap);
			const M3 nl = Mul(AxisAngle(V3{ ap[0], ap[1], ap[2] }, t.deg), FromQuat(a_pose[b].q));
			float    q[4];
			ToQuat(nl, q);
			const float n = std::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
			if (!(n > 0.5f)) {
				continue;
			}
			for (int i = 0; i < 4; ++i)
				a_pose[b].q[i] = q[i] / n;
			for (int c = b; c < a_count; ++c)
				known[c] = 0;
			++done;
		}
		return done;
	}
}
