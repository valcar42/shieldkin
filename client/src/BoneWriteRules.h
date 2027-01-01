#pragma once
// Ragdoll stage 2 (docs/design/ragdoll.md "In the entry"): the bones of a body the server streams are written from the
// stream after the engine's ragdoll driver, not through its bodies. Engine-free (client/test/bone_write_test.cpp).
//
// Why: batch-1120-0452 (KnockHold on) held Orgnar down until the server's end in all three games, and our bodies stayed
// where we wrote them (drift 0.7-2.3 units), but the engine's bones were 13-15 units off the bodies they hang from (its
// ragdoll-to-animation mapping, a constant part 5-14 per bone), so the rendered pose missed the server's by a mean of
// 16.7 units (max 136; limits 2 / 10).
//
// Where (SkyrimVR.exe 1.4.15, read from the binary; Brawl.cpp checks the bytes before it hooks): the graph's post-physics
// update (+0xB26750, BShkbAnimationGraph) runs hkbRagdollDriver::postPhysics (+0xA27730, the ragdoll's pose mapped into
// the generator output), copies the output's pose into the character's pose buffer, stores worldFromModel (+0xB27240,
// at *(graph+0x148)), then writes each animation bone's LOCAL transform into its node: the call at +0xB269D7 to
// +0xB3C260(pose, graph+0x160, count) (`lea rdx,[rsi+0x160]`, so graph = rdx - 0x160). The pose is hkQsTransform per bone
// of the animation skeleton (translation xyz_, rotation x y z w, scale xyz_; game units), in parent space; the engine's
// quaternion-to-matrix (+0x1E0510) is the usual one (FromQuat here).
//
// The rule: on a copy of that pose, each streamed bone's local is replaced so that its world transform (worldFromModel *
// the parent chain * local) is the server's pose for this frame; bones below it keep their locals and so follow it.
// Targets go in bone order (an hkaSkeleton lists parents before children), so a streamed bone under another streamed
// bone is solved against its parent's new transform. Scale stays the engine's (the stream has none).

#include <cmath>
#include <cstddef>
#include <cstdint>
#include <vector>

namespace shieldkin::brawl::bonewrite
{
	struct Qs  // hkQsTransform's layout (0x30)
	{
		float t[4];
		float q[4];  // x, y, z, w
		float s[4];
	};
	static_assert(sizeof(Qs) == 0x30);

	struct M3
	{
		float m[3][3];
	};

	struct Xf  // a rigid transform with a uniform scale (NiTransform's composition)
	{
		M3    r;
		float t[3];
		float s;
	};

	struct Target
	{
		int   bone;    // the animation skeleton's bone index
		float pos[3];  // world, game units
		float rot[4];  // world, x y z w (the stream's)
	};

	inline M3 FromQuat(const float q[4])
	{
		const float x = q[0], y = q[1], z = q[2], w = q[3];
		M3          a;
		a.m[0][0] = 1 - 2 * (y * y + z * z), a.m[0][1] = 2 * (x * y - z * w), a.m[0][2] = 2 * (x * z + y * w);
		a.m[1][0] = 2 * (x * y + z * w), a.m[1][1] = 1 - 2 * (x * x + z * z), a.m[1][2] = 2 * (y * z - x * w);
		a.m[2][0] = 2 * (x * z - y * w), a.m[2][1] = 2 * (y * z + x * w), a.m[2][2] = 1 - 2 * (x * x + y * y);
		return a;
	}

	inline void ToQuat(const M3& a, float q[4])
	{
		const auto& m = a.m;
		const float tr = m[0][0] + m[1][1] + m[2][2];
		if (tr > 0.0f) {
			const float s = std::sqrt(tr + 1.0f) * 2.0f;
			q[3] = 0.25f * s, q[0] = (m[2][1] - m[1][2]) / s, q[1] = (m[0][2] - m[2][0]) / s, q[2] = (m[1][0] - m[0][1]) / s;
		} else if (m[0][0] > m[1][1] && m[0][0] > m[2][2]) {
			const float s = std::sqrt(1.0f + m[0][0] - m[1][1] - m[2][2]) * 2.0f;
			q[3] = (m[2][1] - m[1][2]) / s, q[0] = 0.25f * s, q[1] = (m[0][1] + m[1][0]) / s, q[2] = (m[0][2] + m[2][0]) / s;
		} else if (m[1][1] > m[2][2]) {
			const float s = std::sqrt(1.0f + m[1][1] - m[0][0] - m[2][2]) * 2.0f;
			q[3] = (m[0][2] - m[2][0]) / s, q[0] = (m[0][1] + m[1][0]) / s, q[1] = 0.25f * s, q[2] = (m[1][2] + m[2][1]) / s;
		} else {
			const float s = std::sqrt(1.0f + m[2][2] - m[0][0] - m[1][1]) * 2.0f;
			q[3] = (m[1][0] - m[0][1]) / s, q[0] = (m[0][2] + m[2][0]) / s, q[1] = (m[1][2] + m[2][1]) / s, q[2] = 0.25f * s;
		}
	}

	inline M3 Mul(const M3& a, const M3& b)
	{
		M3 c{};
		for (int i = 0; i < 3; ++i)
			for (int j = 0; j < 3; ++j)
				c.m[i][j] = a.m[i][0] * b.m[0][j] + a.m[i][1] * b.m[1][j] + a.m[i][2] * b.m[2][j];
		return c;
	}

	inline M3 Tr(const M3& a)
	{
		M3 c{};
		for (int i = 0; i < 3; ++i)
			for (int j = 0; j < 3; ++j)
				c.m[i][j] = a.m[j][i];
		return c;
	}

	inline void MulV(const M3& a, const float v[3], float o[3])
	{
		for (int i = 0; i < 3; ++i)
			o[i] = a.m[i][0] * v[0] + a.m[i][1] * v[1] + a.m[i][2] * v[2];
	}

	inline Xf FromQs(const Qs& a)
	{
		Xf x;
		x.r = FromQuat(a.q);
		x.t[0] = a.t[0], x.t[1] = a.t[1], x.t[2] = a.t[2];
		x.s = a.s[0] > 0.0f ? a.s[0] : 1.0f;
		return x;
	}

	// The angle between two rotations, degrees (the pose check's rotation error: the rendered bone's world rotation
	// against the server's for that frame). acos of (trace(a^T b) - 1) / 2, clamped against rounding.
	inline float AngleDeg(const M3& a, const M3& b)
	{
		float tr = 0.0f;
		for (int i = 0; i < 3; ++i)
			for (int k = 0; k < 3; ++k)
				tr += a.m[k][i] * b.m[k][i];
		float c = (tr - 1.0f) * 0.5f;
		c = c > 1.0f ? 1.0f : (c < -1.0f ? -1.0f : c);
		return std::acos(c) * 57.29577951f;
	}

	// The skeleton's scale in the stream against the one drawn here (sim-ragdoll-knock-scaled, batch-1120-1324: the games'
	// Orgnar was 1.03 while the server's ragdoll was 1.29, and the position check passed: BoneWrite puts each bone where the
	// stream says, so a wrongly sized body still lands "right" bone by bone). A bone length is pose-free: for a streamed bone
	// whose parent bone is streamed too, |child - parent| in the stream over its reference length (the animation skeleton's
	// reference local translation, model units) times the scale drawn here (worldFromModel's). 1 when the two agree; the
	// server's scale over this game's otherwise. -1 for a bone too short to read (under kScaleMinLen game units).
	constexpr float kScaleMinLen = 3.0f;
	constexpr float kScaleLimit = 0.04f;  // |mean ratio - 1|: 1.03 vs 1.00 (an NPC's height unmodelled) passes, 1.25 fails
	inline float LengthRatio(const float parent[3], const float child[3], const float refLocalT[3], float drawnScale)
	{
		const float rl = std::sqrt(refLocalT[0] * refLocalT[0] + refLocalT[1] * refLocalT[1] + refLocalT[2] * refLocalT[2]) * drawnScale;
		if (!(rl >= kScaleMinLen)) {
			return -1.0f;
		}
		const float d[3]{ child[0] - parent[0], child[1] - parent[1], child[2] - parent[2] };
		const float r = std::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]) / rl;
		return std::isfinite(r) ? r : -1.0f;
	}
	// The link-up's body-from-node offsets are read from the engine's ragdoll as it is that frame. A body and its bone node agree only
	// when the engine's last step left them so: on a death ragdoll the bodies move fast (the engine's own death push) and the nodes
	// show the step before, so an offset read then is off by the bodies' motion in one frame, for good (review-ragdoll-kill,
	// batch-1120-2333: every bone a constant 2-3 units off at 90 fps in the host's game, 5-6 in Bjorn's slower one; a knock, linked
	// standing still, ~0.04). So the link-up holds the bodies still and reads the offsets on two frames in a row: they are taken when
	// no link's offset moved more than kLinkSteady between them, or after kLinkTries frames regardless (logged).
	constexpr float kLinkSteady = 0.25f;  // game units
	constexpr int   kLinkTries = 6;  // (12 until round 4: the host's corpse took 11 reads, 0.25 s, its link 0.17 s late; read 3 already within 1.5 units)
	enum class LinkRead
	{
		kTake,         // steady: take this frame's offsets
		kHoldAndRead,  // not yet: hold the bodies still and read again next frame
		kTakeUnsteady  // the tries are spent: take them anyway
	};
	// a_maxDelta: the largest change of a link's offset since the frame before (negative: no frame before); a_tries: frames read so far
	inline LinkRead ReadLink(float a_maxDelta, int a_tries)
	{
		if (a_maxDelta >= 0.0f && a_maxDelta <= kLinkSteady) {
			return LinkRead::kTake;
		}
		return a_tries >= kLinkTries ? LinkRead::kTakeUnsteady : LinkRead::kHoldAndRead;
	}

	// the verdict on the mean ratio over a pose check (no samples: not judged, true)
	inline bool ScaleOk(double a_sum, unsigned long long a_n)
	{
		return a_n == 0 || std::fabs(a_sum / static_cast<double>(a_n) - 1.0) <= kScaleLimit;
	}

	// parent * local (a node's world from its parent's world and its local)
	inline Xf Compose(const Xf& p, const Xf& l)
	{
		Xf    o;
		float v[3];
		MulV(p.r, l.t, v);
		o.r = Mul(p.r, l.r);
		for (int i = 0; i < 3; ++i)
			o.t[i] = p.t[i] + p.s * v[i];
		o.s = p.s * l.s;
		return o;
	}

	// the local that puts a child of `p` at rotation `r`, position `t` (scale aside)
	inline void LocalFor(const Xf& p, const M3& r, const float t[3], M3& lr, float lt[3])
	{
		const auto pt = Tr(p.r);
		lr = Mul(pt, r);
		const float d[3]{ t[0] - p.t[0], t[1] - p.t[1], t[2] - p.t[2] };
		MulV(pt, d, lt);
		const float inv = p.s > 0.0f ? 1.0f / p.s : 1.0f;
		for (int i = 0; i < 3; ++i)
			lt[i] *= inv;
	}

	// Rewrite `pose` (count bones of the animation skeleton, parent space) so each target bone's world transform is its
	// target. `parents[i]` is bone i's parent (-1 for a root); `worldFromModel` the graph's own. Targets must be in
	// ascending bone order. Returns how many bones it wrote (a target out of range, or not after its parent, is skipped).
	inline int Apply(Qs* pose, int count, const std::int16_t* parents, int nParents, const Qs& worldFromModel, const Target* targets, int nTargets)
	{
		if (!pose || count <= 0 || !parents || nParents < count || nTargets <= 0) {
			return 0;
		}
		const Xf          wfm = FromQs(worldFromModel);
		std::vector<Xf>   world(static_cast<std::size_t>(count));
		std::vector<char> known(static_cast<std::size_t>(count), 0);
		// world transforms down the parent chain, memoised (a parent's index is below its child's in an hkaSkeleton)
		auto worldOf = [&](int b, auto& self) -> const Xf& {
			if (!known[b]) {
				const int p = parents[b];
				const Xf  l = FromQs(pose[b]);
				world[b] = (p >= 0 && p < b) ? Compose(self(p, self), l) : Compose(wfm, l);
				known[b] = 1;
			}
			return world[b];
		};
		int wrote = 0, last = -1;
		for (int k = 0; k < nTargets; ++k) {
			const auto& tg = targets[k];
			const int   b = tg.bone;
			if (b < 0 || b >= count || b <= last) {
				continue;
			}
			last = b;
			const int p = parents[b];
			const Xf  pw = (p >= 0 && p < b) ? worldOf(p, worldOf) : wfm;
			const M3  r = FromQuat(tg.rot);
			M3        lr;
			float     lt[3];
			LocalFor(pw, r, tg.pos, lr, lt);
			float q[4];
			ToQuat(lr, q);
			const float n = std::sqrt(q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]);
			if (!(n > 0.5f) || !std::isfinite(lt[0] + lt[1] + lt[2])) {
				continue;
			}
			auto& out = pose[b];
			out.t[0] = lt[0], out.t[1] = lt[1], out.t[2] = lt[2];
			for (int i = 0; i < 4; ++i)
				out.q[i] = q[i] / n;
			// its children solve against what it is now (the descendants' memo below it is stale: drop them)
			for (int c = b; c < count; ++c)
				known[c] = 0;
			++wrote;
		}
		return wrote;
	}
	// Apply with each target only a_weight of the way from the engine's own pose (round 15, the get-up's blend out of the
	// stream's last pose, KnockHoldRules.h GetUpBlendWeight): every target's world transform is the engine's (this pose, before
	// any write) moved a_weight toward the target (position lerp, rotation nlerp on the short arc). 1 is Apply; 0 writes nothing.
	inline int ApplyBlend(Qs* pose, int count, const std::int16_t* parents, int nParents, const Qs& worldFromModel, const Target* targets, int nTargets, float a_weight)
	{
		if (!(a_weight > 0.0f) || !pose || count <= 0 || !parents || nParents < count || nTargets <= 0) {
			return 0;
		}
		if (a_weight >= 1.0f) {
			return Apply(pose, count, parents, nParents, worldFromModel, targets, nTargets);
		}
		const Xf        wfm = FromQs(worldFromModel);
		std::vector<Xf> world(static_cast<std::size_t>(count));
		for (int b = 0; b < count; ++b) {
			const int p = parents[b];
			world[b] = (p >= 0 && p < b) ? Compose(world[p], FromQs(pose[b])) : Compose(wfm, FromQs(pose[b]));
		}
		std::vector<Target> blended;
		blended.reserve(static_cast<std::size_t>(nTargets));
		for (int k = 0; k < nTargets; ++k) {
			Target t = targets[k];
			if (t.bone < 0 || t.bone >= count) {
				continue;
			}
			const Xf& e = world[t.bone];
			float     q[4];
			ToQuat(e.r, q);
			float d = 0.0f;
			for (int i = 0; i < 4; ++i)
				d += q[i] * t.rot[i];
			const float sgn = d < 0.0f ? -1.0f : 1.0f, w = a_weight;
			float       l = 0.0f, r[4];
			for (int i = 0; i < 4; ++i) {
				r[i] = q[i] + (t.rot[i] * sgn - q[i]) * w;
				l += r[i] * r[i];
			}
			l = std::sqrt(l > 1e-12f ? l : 1e-12f);
			for (int i = 0; i < 4; ++i)
				t.rot[i] = r[i] / l;
			for (int i = 0; i < 3; ++i)
				t.pos[i] = e.t[i] + (t.pos[i] - e.t[i]) * w;
			blended.push_back(t);
		}
		return blended.empty() ? 0 : Apply(pose, count, parents, nParents, worldFromModel, blended.data(), static_cast<int>(blended.size()));
	}

	// Round 32 (docs/design/ragdoll.md "Round 32", gate [Experimental] GetUpFeet): the engine's get-up on the floor. Round 31's
	// trace: while the engine's clip stands him up (knock state 6) its drawn feet are 13-18 units over his place (standing: 6),
	// the "hovering get-up". The whole pose is moved down (its roots, in world z) until its lowest contact point rests on the
	// floor: each contact bone `contacts[k]` (the feet, the calves' knee joints) at its own rest height `rest[k]` over `floorZ`.
	// Only down, never more than `maxDrop`, nothing within `tol`: a knee already on the floor holds the pose where it is (a
	// raised foot then stays raised: no knee is ever put through the floor). -> the world z moved (<= 0; 0 wrote nothing).
	inline float FloorContact(Qs* pose, int count, const std::int16_t* parents, int nParents, const Qs& worldFromModel, const int* contacts, const float* rest, int nContacts,
		float floorZ, float tol, float maxDrop)
	{
		if (!pose || count <= 0 || !parents || nParents < count || !contacts || !rest || nContacts <= 0 || !std::isfinite(floorZ)) {
			return 0.0f;
		}
		const Xf        wfm = FromQs(worldFromModel);
		std::vector<Xf> world(static_cast<std::size_t>(count));
		for (int b = 0; b < count; ++b) {
			const int p = parents[b];
			world[b] = (p >= 0 && p < b) ? Compose(world[p], FromQs(pose[b])) : Compose(wfm, FromQs(pose[b]));
		}
		float gap = 1e30f;
		for (int k = 0; k < nContacts; ++k) {
			if (contacts[k] >= 0 && contacts[k] < count) {
				gap = std::fmin(gap, world[contacts[k]].t[2] - rest[k] - floorZ);
			}
		}
		if (!(gap > tol) || gap > 1e29f) {
			return 0.0f;
		}
		const float dz = -std::fmin(gap, maxDrop);
		// a root's local is in the graph's model space: (0, 0, dz) in world is wfm.r^T (0, 0, dz) / wfm.s there
		const auto  rt = Tr(wfm.r);
		const float d[3]{ 0.0f, 0.0f, dz };
		float       l[3];
		MulV(rt, d, l);
		const float inv = wfm.s > 0.0f ? 1.0f / wfm.s : 1.0f;
		for (int b = 0; b < count; ++b) {
			if (!(parents[b] >= 0 && parents[b] < b)) {
				for (int i = 0; i < 3; ++i)
					pose[b].t[i] += l[i] * inv;
			}
		}
		return dz;
	}

	// Round 33 (docs/design/ragdoll.md "Round 33"; gate RecoverPlace): the model frame a recovery's world targets are put in. The
	// engine's worldFromModel at graph+0x148 is the one its last post-physics update stored; on a standing, animated actor whose
	// nodes the generated or kept pose writes, it can be a step behind the place the puppet put him at, and every target then
	// lands that far off (the root's world at the draw is his place now): batch-1125-2220 entry @2044, the whole drawn body 12-29
	// units ahead of the stream for 0.15 s on two screens, not on the third. -> `wfm` with its translation at `place` (rotation
	// and scale kept) when the two are more than `tol` apart; the gap (units) in `*gap`. Its rotation stays the engine's: a
	// recovery's heading is the server's yaw, which the puppet sets with the place, so it moves only with it.
	inline Qs AtPlace(const Qs& wfm, const float* place, float tol, float* gap)
	{
		Qs          out = wfm;
		const float d[3]{ place[0] - wfm.t[0], place[1] - wfm.t[1], place[2] - wfm.t[2] };
		const float g = std::sqrt(d[0] * d[0] + d[1] * d[1] + d[2] * d[2]);
		if (gap) {
			*gap = g;
		}
		if (g > tol) {
			for (int i = 0; i < 3; ++i)
				out.t[i] = place[i];
		}
		return out;
	}

	// Round 40 (docs/design/ragdoll.md "Round 40"; gate GetUpFrame): the get-up's first frame. On the frame the engine's get-up clip
	// starts (knock state 5 -> 6) the worldFromModel at graph+0x148 is the clip's own start frame, taken from the ragdoll: up to 35
	// units and 20-170 deg from the actor's place and heading, where the root is drawn (the puppet holds him at the server's place).
	// Every world target of the get-up blend (or a recovery) put in that frame is drawn rigidly turned and shifted by the difference:
	// batch-1126-1250/892391af, 14 of 36 get-up starts over the three games, the whole body turned 20-159 deg and moved 30-43 units
	// for one trace sample (fit residual under 2 units), `snap_getup` up to 120 units; the next frame the stored frame is back at his
	// place. -> when the stored frame is more than `tol` from `place`, the frame at his place with the rotation of the last frame
	// that was at his place (`good`, when `haveGood`: his heading does not change across the clip's start, yaw 1.190 -> 1.192); with
	// no good frame, AtPlace's (translation only). The gap in `*gap`; `*rebuilt` says whether the frame was replaced.
	inline Qs AtDrawFrame(const Qs& wfm, const float* place, const Qs& good, bool haveGood, float tol, float* gap, bool* rebuilt)
	{
		float g = 0.0f;
		Qs    out = AtPlace(wfm, place, tol, &g);
		if (gap) {
			*gap = g;
		}
		const bool off = g > tol;
		if (off && haveGood) {
			for (int i = 0; i < 4; ++i) {
				out.q[i] = good.q[i];
				out.s[i] = good.s[i];
			}
		}
		if (rebuilt) {
			*rebuilt = off;
		}
		return out;
	}
}
