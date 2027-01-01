#pragma once

#include <algorithm>
#include <cmath>

// Engine-free rules for a server knock-down shown in a game (docs/design/ragdoll.md "In the entry", stage 1;
// docs/re/RAGDOLL.md section 3). Tested by client/test/knock_hold_test.cpp (tools/test/test_knock_hold.py).
//
// The engine's knock state (the actor's +0xC0 bits 25-27, the process update +0x686D80) gets a knocked-down actor up when
// its ragdoll is still (+0x600DF0, called once, at +0x687164) or when the 15 s down timer runs out. In a puppet game the
// bodies are the server's, so the engine's own still test is not the rule: it passed on the second driven frame in
// batch-1120-0305 (the first frame's velocities are a finite difference over a frame the view did not have yet), the get-up
// played and the bones were the animation's (pose error 71 units). The server already runs the same still rule
// (sk-sim phys.rs, ragdoll_rules::still_for_getup) and says when with its `end`: so while the server streams the actor
// knocked down the engine is told "not still", and for a short window after the `end` it is told "still", so every game's
// get-up starts on the server's word. The 15 s timer path is left alone (the server's rule has the same 15 s).

namespace shieldkin::brawl::knock
{
	// the engine's knock states as the game logs them (VR 1.4.15, docs/re/RAGDOLL.md 3; seen in batch-1120-0305:
	// 0 -> 2 -> 1 -> 5 -> 6 for a PushActorAway)
	constexpr int kNormal = 0;
	constexpr int kDownA = 1, kLeadInA = 2, kDownB = 3, kLeadInB = 4;
	constexpr int kGetUpStart = 5, kGetUp = 6;

	inline bool Down(int a_ks) { return a_ks == kDownA || a_ks == kDownB; }
	inline bool LeadIn(int a_ks) { return a_ks == kLeadInA || a_ks == kLeadInB; }
	inline bool GettingUp(int a_ks) { return a_ks == kGetUpStart || a_ks == kGetUp; }
	// Round 32 (gate GetUpFeet, BoneWriteRules.h FloorContact): the get-up's floor contacts' rest heights over his place (units): the
	// feet (L, R; standing, measured in every game: the foot bone 6.3-6.6 over the place), then the calves' knee joints (L, R; a knee
	// on the floor: the lowest the round 31 trace drew at the kneel, 1-4). The pose is lowered only past kFeetTol, at most kFeetMaxDrop.
	constexpr float kFeetRest[4]{ 6.0f, 6.0f, 3.0f, 3.0f };
	constexpr float kFeetTol = 1.5f;
	constexpr float kFeetMaxDrop = 20.0f;

	// how long after the server's `end` the engine is told "still" (it starts the get-up on its next process update; a
	// game at 11 fps needs a frame or two; past this the engine's own test decides again)
	constexpr double kReleaseWindow = 2.0;

	enum class Still
	{
		kEngine,    // not ours: the engine's own test
		kNotStill,  // the server holds it down
		kStill      // the server's `end`: get up now
	};

	// a_held: the server streams this actor knocked down now (this game resolved it this frame);
	// a_releasedAt: when the server's `end` handed it back here (< 0: not handed back); a_now: this game's clock
	inline Still Decide(bool a_held, double a_releasedAt, double a_now)
	{
		if (a_held) {
			return Still::kNotStill;
		}
		if (a_releasedAt >= 0.0 && a_now >= a_releasedAt && a_now - a_releasedAt <= kReleaseWindow) {
			return Still::kStill;
		}
		return Still::kEngine;
	}

	// Which driven frames the pose check judges: the engine must have the actor in its ragdoll (down) or dead for its
	// ragdoll driver to pose the bones from the bodies. A lead-in frame (the engine's first frame or two after the ask) is
	// not judged; a get-up while the server still streams the actor down is the engine leaving early, a failure by itself.
	enum class Frame
	{
		kJudge,
		kSkip,
		kEarlyUp
	};

	inline Frame Classify(int a_ks, bool a_dead)
	{
		if (a_dead || Down(a_ks)) {
			return Frame::kJudge;
		}
		if (GettingUp(a_ks) || a_ks == kNormal) {
			return Frame::kEarlyUp;
		}
		return Frame::kSkip;
	}

	// The engine's own knock-down on an actor here (gate PuppetNoLocalKnock; the KnockExplosion entry hook, KnockProbe.cpp).
	// Unrelenting Force's ragdoll is a script (VoicePushEffectScript: Caster.PushActorAway(Target, 15), docs/re/RAGDOLL.md 2):
	// in the shouter's game it would knock the server's NPC down locally, before and apart from the server's fall. A server-run
	// actor goes down here only by the server's word: the call BrawlBodies makes itself to take the server's knock-down over
	// (its token PushActorAway, `a_asked`) runs; any other is refused. Everything else is the engine's.
	enum class LocalKnock
	{
		kRun,
		kRefuse
	};

	inline LocalKnock OnLocalKnock(bool a_serverRun, bool a_asked)
	{
		return !a_serverRun || a_asked ? LocalKnock::kRun : LocalKnock::kRefuse;
	}

	// The entry blend (gate LinkBlend; docs/design/ragdoll.md "Blend and sync"): at link-up the drawn bones go from the
	// pose this game was animating (captured on the link frame) to the server's stream over kLinkBlend seconds, per bone
	// (position lerp, rotation nlerp on the short arc), eased. Purely visual: the weight reaches 1 at kLinkBlend and the
	// drawn pose is the stream's from then on, the same on every screen. The weight is a function of the server tick shown
	// (the stream's own clock), not of this game's link time, so every game is at the same weight for the same server tick
	// however late it linked: a game that linked late is already further into the blend.
	// Round 15 (ragdoll.md "Blend and sync, round 15"): 0.15 s blended a 13-19 unit gap in three 0.05 s samples, a snap of 14-19
	// units a sample in every game (batch-1123-1819 sim-ragdoll-knock: the smoothstep's steepest step is 1.5 x gap x dt / T).
	// Over 0.35 s the same gap is a 5-6 unit step at most; and the gap is now carried with the stream (OffsetBone), so the
	// first frames move at the stream's own speed instead of starting from a frozen pose.
	constexpr double kLinkBlend = 0.35;  // seconds of server time

	// the weight of the stream at a_since seconds of server time after the stream's first frame (0: all the animation)
	inline float LinkWeight(double a_since)
	{
		if (!(a_since > 0.0)) {
			return 0.0f;
		}
		if (a_since >= kLinkBlend) {
			return 1.0f;
		}
		const double u = a_since / kLinkBlend;
		return static_cast<float>(u * u * (3.0 - 2.0 * u));  // smoothstep: no velocity jump at either end
	}

	// The late link's replay (round 17; ragdoll.md "Blend and sync, round 17"). The engine takes the actor into its ragdoll a few of
	// its frames after the ask; at a low frame rate, or from its knock state 6, that was 0.39-0.66 s after the stream began
	// (batch-1123-2208 review-ragdoll-knock tick 5512, 9 fps in Bjorn's game). The view was sampled at this game's render time, so
	// the link frame was already 0.36-0.68 s into the fall: the entry blend was over (LinkWeight 1) and the first driven frame drew
	// him lying 3-5 m away: no fall on two screens, a 127-unit jump on the host's. Now a late link plays the stream from its first
	// tick: the pose is sampled ReplayLag seconds behind the render time, the lag shrinking to nothing over kCatchUp x the lag
	// (smoothstep: the playback speed 1 at both ends, at most 1 + 1.5 / kCatchUp in the middle). Every screen shows the whole fall;
	// the late screen is behind by at most the lag it linked with, for at most kCatchUpMax seconds, then on the same tick as the rest.
	constexpr double kCatchUp = 2.5;      // seconds of catch-up per second of lag (peak playback speed 1.6x)
	constexpr double kCatchUpMin = 0.3;   // seconds
	constexpr double kCatchUpMax = 1.6;   // seconds: a knock lasts 2-3 s; the lag is gone well before the `end`
	constexpr double kReplayMin = 1.0 / 54.0;  // a lag under one server tick is not replayed
	constexpr double kReplayMax = 4.0;    // seconds: the view keeps about 5 s of a body's frames (sk-sim bodies.rs KEEP)
	// the lag to replay from, at the link frame: the render tick a_rt minus the stream's first tick a_first, in seconds
	inline double ReplayStart(double a_rt, unsigned long long a_first, double a_tickHz = 54.0)
	{
		if (!(a_rt >= 0.0) || a_first == 0) {
			return 0.0;
		}
		const double lag = (a_rt - static_cast<double>(a_first)) / a_tickHz;
		return lag < kReplayMin ? 0.0 : (std::min)(lag, kReplayMax);
	}
	// how long the catch-up of a lag a_lag0 takes
	inline double CatchUpSpan(double a_lag0)
	{
		return (std::clamp)(a_lag0 * kCatchUp, kCatchUpMin, kCatchUpMax);
	}
	// the lag still shown a_sinceLink seconds (this game's clock) after the link
	inline double ReplayLag(double a_lag0, double a_sinceLink)
	{
		if (!(a_lag0 > 0.0)) {
			return 0.0;
		}
		if (!(a_sinceLink > 0.0)) {
			return a_lag0;
		}
		const double t = CatchUpSpan(a_lag0);
		if (a_sinceLink >= t) {
			return 0.0;
		}
		const double u = a_sinceLink / t;
		return a_lag0 * (1.0 - u * u * (3.0 - 2.0 * u));
	}

	// one bone: a_from (the drawn animation pose) toward a_to (the stream), weight a_w; pos[3], rot[4] (x, y, z, w)
	inline void BlendBone(const float a_fromPos[3], const float a_fromRot[4], const float a_toPos[3], const float a_toRot[4], float a_w, float a_outPos[3], float a_outRot[4])
	{
		const float w = (std::clamp)(a_w, 0.0f, 1.0f);
		for (int i = 0; i < 3; ++i) {
			a_outPos[i] = a_fromPos[i] + (a_toPos[i] - a_fromPos[i]) * w;
		}
		float d = 0.0f;
		for (int i = 0; i < 4; ++i) {
			d += a_fromRot[i] * a_toRot[i];
		}
		const float sgn = d < 0.0f ? -1.0f : 1.0f;
		float       q[4], l = 0.0f;
		for (int i = 0; i < 4; ++i) {
			q[i] = a_fromRot[i] + (a_toRot[i] * sgn - a_fromRot[i]) * w;
			l += q[i] * q[i];
		}
		l = std::sqrt((std::max)(l, 1e-12f));
		for (int i = 0; i < 4; ++i) {
			a_outRot[i] = q[i] / l;
		}
	}

	// one bone, the offset form (round 15): the gap between the drawn animation pose (a_fromPos/Rot, on the link frame) and the
	// stream on that same frame (a_atPos/Rot) is carried along with the stream now (a_toPos/Rot) and shrinks to nothing as a_w
	// goes to 1: out = to + (from - at) x (1 - w), the turn likewise (the world turn from `at` to `from`, scaled by 1 - w on the
	// short arc, put before `to`). At w 1 it is the stream; at w 0 it is the animation pose moved as the stream moves, so the
	// body leaves the animation at the stream's velocity (its fall starts at once) rather than from a pose frozen on the link
	// frame. The same function on every screen, weighted by the server time shown (LinkWeight).
	inline void OffsetBone(const float a_fromPos[3], const float a_fromRot[4], const float a_atPos[3], const float a_atRot[4], const float a_toPos[3], const float a_toRot[4], float a_w,
		float a_outPos[3], float a_outRot[4])
	{
		const float k = 1.0f - (std::clamp)(a_w, 0.0f, 1.0f);
		for (int i = 0; i < 3; ++i) {
			a_outPos[i] = a_toPos[i] + (a_fromPos[i] - a_atPos[i]) * k;
		}
		// d = from * conj(at): the world turn that takes `at` to `from`
		const float ax = -a_atRot[0], ay = -a_atRot[1], az = -a_atRot[2], aw = a_atRot[3];
		const float fx = a_fromRot[0], fy = a_fromRot[1], fz = a_fromRot[2], fw = a_fromRot[3];
		float       d[4] = { fw * ax + fx * aw + fy * az - fz * ay, fw * ay - fx * az + fy * aw + fz * ax, fw * az + fx * ay - fy * ax + fz * aw, fw * aw - fx * ax - fy * ay - fz * az };
		if (d[3] < 0.0f) {
			for (float& c : d) {
				c = -c;
			}
		}
		// k of it: nlerp from the identity
		float e[4] = { d[0] * k, d[1] * k, d[2] * k, 1.0f + (d[3] - 1.0f) * k }, l = 0.0f;
		for (float c : e) {
			l += c * c;
		}
		l = std::sqrt((std::max)(l, 1e-12f));
		for (float& c : e) {
			c /= l;
		}
		// out = e * to
		const float tx = a_toRot[0], ty = a_toRot[1], tz = a_toRot[2], tw = a_toRot[3];
		float       o[4] = { e[3] * tx + e[0] * tw + e[1] * tz - e[2] * ty, e[3] * ty - e[0] * tz + e[1] * tw + e[2] * tx, e[3] * tz + e[0] * ty - e[1] * tx + e[2] * tw,
				  e[3] * tw - e[0] * tx - e[1] * ty - e[2] * tz };
		l = 0.0f;
		for (float c : o) {
			l += c * c;
		}
		l = std::sqrt((std::max)(l, 1e-12f));
		for (int i = 0; i < 4; ++i) {
			a_outRot[i] = o[i] / l;
		}
	}

	// The get-up's place and heading, the server's (round 15; ragdoll.md "Blend and sync, round 15"). The engine's get-up stood him
	// 28-32 units and 40-49 deg from the server's place in every game (batch-1123-1819 sim-ragdoll-knock: its own alignment of the
	// clip on the ragdoll, which the server's rule only approximates), and the puppet then glided him there in 0.75 s and turned him
	// at once on standing. Now the server's place and heading are the get-up's end: while the engine's clip plays, every game moves
	// the actor's place and heading the rest of the way to the server's by the same share of the server's get-up time (the shown
	// server tick from the `end` to the get-up's end, smoothstep), so he stands where and as the server says at the moment the server
	// says, on every screen, and the hand-back has nothing left to glide. A game whose engine starts its clip late closes the whole gap
	// over what is left of the window (WarpStep), never in one frame.
	// the share of the get-up done at server tick a_rt (the `end` at a_end, the get-up's end at a_until): 0 before, 1 from a_until
	inline float WarpWeight(double a_rt, unsigned long long a_end, unsigned long long a_until)
	{
		if (!(a_rt >= 0.0) || a_until <= a_end) {
			return a_until > 0 && a_rt >= static_cast<double>(a_until) ? 1.0f : 0.0f;
		}
		const double u = (a_rt - static_cast<double>(a_end)) / static_cast<double>(a_until - a_end);
		if (u <= 0.0) {
			return 0.0f;
		}
		if (u >= 1.0) {
			return 1.0f;
		}
		return static_cast<float>(u * u * (3.0 - 2.0 * u));
	}
	// the fraction of what is left of the gap to close this frame: the weight went from a_prev (applied last frame) to a_w
	inline float WarpStep(float a_prev, float a_w)
	{
		if (a_w >= 1.0f || a_prev >= 1.0f) {
			return 1.0f;
		}
		if (!(a_w > a_prev)) {
			return 0.0f;
		}
		return (a_w - a_prev) / (1.0f - a_prev);
	}
	// The get-up on the real surface (round 17; ragdoll.md "Blend and sync, round 17", the fire-pit rim). The warp moved only the place's
	// x and y: the engine lays its clip's frame 0 at the actor's place, which its ragdoll left at the body's root height, so a body that lay
	// bent over the fire pit's rim (its root 45-66 units up, the server's place on the floor at 11) got up flat at rim height, legs up, and
	// hovered there until the hand-back (batch-1123-2208 review-ragdoll-entry 22:45:29, every game). Now the height comes down to the
	// server's place as a body falls from that height (a free fall's time, sqrt(2 h / g): 0.32 s from 35 units), from the engine's knock
	// state 5 on: he slides off the rim to the floor and gets up there. Every screen the same rule from the same server place; a game whose
	// engine starts its get-up later drops later by as much (0.05 s between the games in that run).
	constexpr double kGravityU = 686.0;  // units / s^2 (9.8 m/s^2)
	constexpr float  kDropMin = 4.0f;    // units: a smaller height is the place's own noise, closed by the x/y warp's share
	// the share of the height gap a_gap (units, the actor over the server's place) fallen a_since seconds after the drop began
	inline float DropShare(float a_gap, double a_since)
	{
		if (!(a_gap > kDropMin)) {
			return 1.0f;
		}
		if (!(a_since > 0.0)) {
			return 0.0f;
		}
		const double t = std::sqrt(2.0 * a_gap / kGravityU), u = a_since / t;
		return u >= 1.0 ? 1.0f : static_cast<float>(u * u);
	}

	// The actor's place through the ragdoll (round 18; ragdoll.md "Blend and sync, round 18", the hand-back's place jump). Through its
	// ragdoll the engine keeps the actor's reference where the knock began and sets it to the ragdoll's root only at knock state 5: in
	// batch-1123-2208 it jumped 62-346 units in one frame there, every knock, every game (seen where a bone follows the reference for a
	// frame: the host's bone 12, 17.7 units). The server's own rule moves the actor's place with the body every tick (sk-sim phys.rs: "the
	// actor's place follows the root bone", over the root at the lowest body's height), and the puppet stream carries that place. So while
	// the streamed body is drawn (knock states 1-4: the lead-in and the down states; a living actor, a corpse's place is the engine's own
	// to keep), the reference follows the server's place each frame: at state 5 the engine's set is a step of a few units, not metres.
	// A sample further than kFollowJumpU from the reference in one frame is not followed (a stale or reset frame: the body moves at most
	// 38 m/s, 266 units in a 10 fps frame); the next good one is.
	constexpr float kFollowJumpU = 400.0f;
	inline bool FollowsBody(int a_ks, bool a_dead, bool a_driven) { return a_driven && !a_dead && (Down(a_ks) || LeadIn(a_ks)); }
	// the reference's next place: the server's place a_to, unless it is a jump past kFollowJumpU from a_at (then a_at kept); false: kept
	inline bool FollowStep(const float a_at[3], const float a_to[3], float a_out[3])
	{
		const float dx = a_to[0] - a_at[0], dy = a_to[1] - a_at[1], dz = a_to[2] - a_at[2];
		const bool  ok = std::isfinite(dx) && std::isfinite(dy) && std::isfinite(dz) && dx * dx + dy * dy + dz * dz <= kFollowJumpU * kFollowJumpU;
		for (int k = 0; k < 3; ++k) {
			a_out[k] = ok ? a_to[k] : a_at[k];
		}
		return ok;
	}

	// An `end` and the next knock in one arrival (round 18; ragdoll.md "Blend and sync, round 18", melee-orgnar on b43d43fb). A blow at
	// the get-up's first tick: the server ended the knock at tick 2643 and knocked him down again at 2644. Two games got the end first
	// (their stream lost the body: handed back, the engine's get-up began, then the new knock linked); the third, 7 ticks behind, got the
	// end and the new stream's first frame together, so the body never left its stream there and the end was never acted on (4 knock-downs
	// logged against 5). An end is an event: every game acts on it at its tick. The body drawn since a_linkedFirst (the stream's first tick
	// when it linked here) has ended and begun again when the stream's first tick now is past an end that is at or after a_linkedFirst;
	// hand it back once the render time a_rt reaches that end (the same server tick on every screen), then the new stream links as new.
	// Balance without a fall (round 25; docs/design/ragdoll.md "Round 25", sk-sim recover.rs): a blow the server says he keeps his feet
	// through streams a *recovering* body (bodies.rs F_RECOVER, with its hand-back tick). The actor is not handed to the engine's
	// ragdoll: the streamed bones are laid over his animation (the engine's stagger clip, started by the Rock event) with this weight
	// of server time: up over kRecoverIn from the stream's first tick, held, down over kRecoverOut before the hand-back tick, so the
	// engine's clip shows only at the two ends and in between every screen draws the server's body. A function of the server tick
	// shown, so every game is at the same weight for the same tick.
	// round 28: 0.15 s (was 0.1; the reviewer saw upright to a crouch in under 50 ms: that pop was the write not shown on a graph that
	// did not regenerate, Brawl.cpp CachedBoneHook, then shown at full weight; 0.15 s is a blend the eye reads as motion)
	constexpr double kRecoverIn = 0.3;    // seconds of server time (round 29: 0.3; the server body now starts in his animated pose and eases into the clip over ENTER_S 0.3, recover.rs)
	constexpr double kRecoverOut = 0.5;   // seconds of server time (round 29: 0.5; the server is in his standing pose, still, from HOLD_END_S 0.2 s before the hand-back, after a RECENTER_S 0.4 s ease)
	// -> the stream's weight over the animation at server tick a_rt for a recovery whose stream began at a_first and is handed back at
	// a_until (ticks; a_until 0 or before a_first: not a recovery, 0)
	inline float RecoverWeight(double a_rt, unsigned long long a_first, unsigned long long a_until, double a_tickHz = 54.0)
	{
		if (a_until <= a_first || !(a_rt > static_cast<double>(a_first))) {
			return 0.0f;
		}
		const double in = (a_rt - static_cast<double>(a_first)) / a_tickHz / kRecoverIn;
		const double out = (static_cast<double>(a_until) - a_rt) / a_tickHz / kRecoverOut;
		const double u = (std::min)({ in, out, 1.0 });
		if (!(u > 0.0)) {
			return 0.0f;
		}
		return static_cast<float>(u * u * (3.0 - 2.0 * u));
	}
	// Round 28: the hand-back. The server's `end` takes the body out of the view when it arrives, which is DELAY_TICKS (8) of server
	// time before this game shows the hand-back tick: the weight was cut from ~0.37 to 0 in one frame (the pop at the hand-back), at
	// a moment set by the network, not the server tick (the screens disagreed on the stand-up by up to ~250 ms). The last streamed
	// pose is kept and drawn on with RecoverWeight until the shown tick reaches the hand-back. -> keep drawing a recovery's last pose
	// at server tick a_rt (its stream gone)? Not past the hand-back, and never longer than kRecoverTailMax of server time after the
	// pose's own tick a_lastTick (a lost clock or a stream that stopped early must not hold a pose).
	constexpr double kRecoverTailMax = 0.6;  // seconds of server time
	inline bool RecoverTail(double a_rt, unsigned long long a_lastTick, unsigned long long a_until, double a_tickHz = 54.0)
	{
		return a_until > 0 && a_rt >= 0.0 && a_rt < static_cast<double>(a_until) && a_rt - static_cast<double>(a_lastTick) < kRecoverTailMax * a_tickHz;
	}
	// Round 39 (gate RecoverHold, default 1; ragdoll.md "Round 39"): the hunch's snap. The weight above fades over the last 0.5 s before the
	// hand-back onto the engine's stagger clip, whose end is still hunched; 0.35 s after the hand-back the engine's clip jumps to its idle in
	// ~0.1 s (round 36's trace: head 102 -> 117 units), and that jump was the snap the reviewer saw. Now the server's body is drawn at full
	// weight through the hand-back and kRecoverHoldS past it (the engine's clip runs out under it, unseen), then faded out over
	// kRecoverHeldOut onto the engine's idle: the snap is never drawn, and the fade is a function of the server tick, the same on every screen.
	constexpr double kRecoverHoldS = 0.45;   // seconds of server time past the hand-back (the engine's clip ended ~0.35 s after it in round 36's trace)
	constexpr double kRecoverHeldOut = 0.3;  // seconds of server time
	inline float RecoverWeightHeld(double a_rt, unsigned long long a_first, unsigned long long a_until, double a_tickHz = 54.0)
	{
		if (a_until <= a_first || !(a_rt > static_cast<double>(a_first))) {
			return 0.0f;
		}
		const double in = (a_rt - static_cast<double>(a_first)) / a_tickHz / kRecoverIn;
		const double out = (static_cast<double>(a_until) + (kRecoverHoldS + kRecoverHeldOut) * a_tickHz - a_rt) / a_tickHz / kRecoverHeldOut;
		const double u = (std::min)({ in, out, 1.0 });
		if (!(u > 0.0)) {
			return 0.0f;
		}
		return static_cast<float>(u * u * (3.0 - 2.0 * u));
	}
	// -> keep drawing the recovery's last pose (its stream gone) at server tick a_rt with the held weight? Until the fade has run out, and
	// never a pose older than its own tick by more than kRecoverTailMax plus the hold and the fade
	inline bool RecoverTailHeld(double a_rt, unsigned long long a_lastTick, unsigned long long a_until, double a_tickHz = 54.0)
	{
		const double past = (kRecoverHoldS + kRecoverHeldOut) * a_tickHz;
		return a_until > 0 && a_rt >= 0.0 && a_rt < static_cast<double>(a_until) + past && a_rt - static_cast<double>(a_lastTick) < kRecoverTailMax * a_tickHz + past;
	}
	// Round 39: the striker's game played an NPC's stagger and recoil on its own prediction (Sim.cpp ShowCombat, rollback 1), 0.28 s before
	// the server's word reached every game (kill scene, batch-1126-1152: predicted 09:07:42.693, settled 42.975), so its engine's clip ran
	// ahead of the other screens' and of the server's recovery. -> play this combat effect's reaction (stagger, recoil) now? `a_rollback`:
	// 0 another's blow, 1 our prediction, 2 the server's settled word on our predicted blow. Our own player's reactions keep the prediction
	// (its body is its own game's); everyone else's wait for the server's word, which every game gets at once.
	inline bool PlayReactionNow(int a_rollback, bool a_ourPlayer, bool a_holdForServer = true)
	{
		if (!a_holdForServer) {
			return a_rollback != 2;
		}
		if (a_ourPlayer) {
			return a_rollback != 2;
		}
		return a_rollback != 1;
	}

	inline bool EndedThenReknocked(unsigned long long a_linkedFirst, unsigned long long a_first, unsigned long long a_end, double a_rt)
	{
		return a_linkedFirst > 0 && a_end >= a_linkedFirst && a_first > a_end && a_rt >= static_cast<double>(a_end);
	}

	// heading a_from turned toward a_to (radians) by a_f of the short way
	inline float TurnToward(float a_from, float a_to, float a_f)
	{
		constexpr float kPi = 3.14159265f;
		float           d = std::fmod(a_to - a_from, 2.0f * kPi);
		if (d > kPi) {
			d -= 2.0f * kPi;
		} else if (d < -kPi) {
			d += 2.0f * kPi;
		}
		float h = a_from + d * (std::clamp)(a_f, 0.0f, 1.0f);
		h = std::fmod(h, 2.0f * kPi);
		return h < 0.0f ? h + 2.0f * kPi : h;
	}

	// The get-up's first frames (round 15): the engine's clip starts from its own frame 0 laid on the ragdoll, 9-10 units a sample
	// from the stream's last pose in every game (batch-1123-1819; 17-20 before, 45-48 from behind). The bones are blended out of the
	// stream's last pose into the engine's clip over kGetUpBlend of server time from the `end` (BrawlBodies writes the last pose
	// with this weight over the engine's own, BoneWriteRules.h ApplyBlend), so the clip takes over with no jump on any screen.
	constexpr double kGetUpBlend = 0.4;  // seconds of server time
	// (round 16, measured: batch-1123-2208 review-ragdoll-knock/-entry, every game) the engine lies in knock state 5 for 0.35-0.42 s
	// after the `end` and starts its clip (knock state 6) only then: a blend timed from the `end` was over before the clip began, and
	// the clip's first frames jumped 15-17 units a sample (bone 17) in every game. The blend's clock starts at this game's first frame
	// of the clip (knock state 6, or 0 when the engine skips it); the last pose is held whole until then. Measured in server ticks from
	// that frame, so the games differ only by when their engines start the clip (0.05 s between them in that run).
	// -> seconds of the blend done (0 before the clip has started here: the weight 1)
	inline double GetUpBlendClock(double a_shownTick, double a_clipTick, double a_tickHz = 54.0)
	{
		if (a_clipTick < 0.0 || a_shownTick < a_clipTick) {
			return 0.0;
		}
		return (a_shownTick - a_clipTick) / a_tickHz;
	}
	// is this knock state the engine's get-up clip (or past it)?
	inline bool GetUpClipStarted(int a_knockState) { return a_knockState == 6 || a_knockState == 0; }

	// Round 36 (gate GetUpHold; ragdoll.md "Round 36"): the engine chooses its get-up (the heading and the clip, from its own ragdoll's
	// head, root and spine bodies: docs/re/RAGDOLL.md 3) in the 0.2-0.4 s between the server's `end` and its clip's first frame. The
	// client stopped placing those bodies at the `end`, so each game's ragdoll fell on from the last pose under its own physics for
	// those frames and could choose differently (the tenet's failure). Now the bodies are held at the stream's last pose, at rest
	// (velocity 0: the engine's still test passes on its own), until this game's engine starts its clip, so every engine chooses from
	// the server's pose. Bounded: never past kPoseHoldMax of this game's time after the `end` (a game whose engine never gets him up).
	constexpr double kPoseHoldMax = 0.8;  // seconds
	// hold the engine's bodies at the server's last pose this frame? (a_sinceEnd: this game's seconds since it acted on the `end`)
	inline bool HoldLastPose(bool a_dead, int a_knockState, double a_sinceEnd)
	{
		if (a_dead || !(a_sinceEnd >= 0.0) || a_sinceEnd >= kPoseHoldMax) {
			return false;
		}
		return !GetUpClipStarted(a_knockState);  // down, the lead-in, or the get-up's start (5): the engine still chooses
	}
	// Which get-up clip the engine played, read from how long its clip (knock state 6) ran: a human's mt_getupfromback lasts 5.67 s,
	// mt_getupfromfront 3.33 s (docs/re/RAGDOLL.md 3). a_ran: the clip's seconds so far; a_ended: the engine is back to state 0.
	// -> 1 from his back, 0 from his front, -1 not known yet (still running under the split) or not a human's length
	constexpr double kClipBackS = 5.67, kClipFrontS = 3.33;
	inline int EngineClipSide(double a_ran, bool a_ended)
	{
		constexpr double split = 0.5 * (kClipBackS + kClipFrontS);
		if (!(a_ran >= 0.0)) {
			return -1;
		}
		if (a_ran >= split) {
			return a_ran <= kClipBackS + 1.0 ? 1 : -1;
		}
		return a_ended && a_ran >= kClipFrontS - 1.0 ? 0 : -1;
	}
	// the last streamed pose's weight a_since seconds of server time after the `end` (1 at the end, 0 from kGetUpBlend)
	inline float GetUpBlendWeight(double a_since)
	{
		if (!(a_since > 0.0)) {
			return 1.0f;
		}
		if (a_since >= kGetUpBlend) {
			return 0.0f;
		}
		const double u = a_since / kGetUpBlend;
		return static_cast<float>(1.0 - u * u * (3.0 - 2.0 * u));
	}

	// The hand-back glide (gate GetUpGlide; docs/design/ragdoll.md "Blend and sync, round 3"): when the engine's get-up
	// ends and the puppet takes the actor again, the server's place and the engine's standing place differ by whatever
	// the server's get-up place rule misses (34 units before the rule, measured; 4-10 after). The puppet's first write
	// used to put him at the server's place at once: a visible warp on every screen. Now the actor's own place is the
	// start: the gap left decays as exp(-t / kGlideTau), gone (under kGlideDone of it) in about 0.75 s.
	constexpr double kGlideTau = 0.25;    // seconds
	constexpr double kGlideSpan = 1.0;    // seconds: after this the glide is over whatever is left
	constexpr float  kGlideMax = 256.0f;  // units: a gap past this is not a get-up's (a teleport): no glide

	// the share of the hand-back gap still shown a_since seconds after the puppet took him (1 at 0, 0 from kGlideSpan)
	inline float GlideLeft(double a_since)
	{
		if (!(a_since > 0.0)) {
			return 1.0f;
		}
		if (a_since >= kGlideSpan) {
			return 0.0f;
		}
		return static_cast<float>(std::exp(-a_since / kGlideTau) * (1.0 - a_since / kGlideSpan));
	}

	// Who gives the server's body an engine ragdoll to drive here (docs/design/ragdoll.md "Blend and sync, round 4", bug A).
	// The engine's ragdoll driver poses the bone nodes from the bodies only while it has the actor dead or in a knock
	// state. A server corpse used to wait for "dead here", and a story-critical NPC is not dead here for long: the
	// engine sends an essential one to bleedout, and the Story Guardian puts him back up 30 ms after the local kill
	// (batch-1122-0647 review-ragdoll-kill, Bjorn and Freya: "GUARDIAN restored Orgnar", then "waits: dead here no"
	// until the next kill a second later: the link-up 0.88 s late, the body standing between kills, 72-123 units off
	// the stream). Now a corpse alive here is taken by the same token knock-down a server knock-down uses: the link
	// does not wait on the engine's death at all. kAsk again only when the engine has let him go (knock state back to
	// 0) kReask seconds after the last ask: the engine's own 15 s knock timer (docs/re/RAGDOLL.md 3) stands him up.
	enum class Engine
	{
		kDrive,  // the engine has him dead or down: drive its ragdoll from the stream
		kAsk,    // alive here and not down: ask for its knock-down (PushActorAway, a token force)
		kWait    // asked, not down yet
	};
	constexpr double kReask = 2.0;  // seconds
	// (r1071, 12-27, gate KnockReaskUntaken) An ask the engine never took is not "let go": build 470's melee-orgnar, the server's second knock-down
	// of Orgnar lasted 1.92 s, the host's one ask was lost, and the next was due at 2.0 s: he stood on that screen through the whole fall.
	// Taken, it shows within 0.03-0.12 s; so an untaken one is asked again after kReaskUntaken, kUntakenTries times (an actor the engine will
	// not knock down staggers at each ask), then every kReask as before. A first push that was only slow comes after the second was taken
	// and is refused (OnLocalKnock: no longer asked).
	constexpr double kReaskUntaken = 0.5;  // seconds
	constexpr int    kUntakenTries = 3;
	// a_taken: the engine had him down or in the lead-in since the last ask; a_asks: this stream's asks so far
	constexpr double ReaskAfter(bool a_gate, bool a_taken, int a_asks) { return a_gate && !a_taken && a_asks <= kUntakenTries ? kReaskUntaken : kReask; }
	// a_inWorld: its ragdoll's bodies are in the Havok world; a_dead: dead here; a_ks: the engine's knock state;
	// a_sinceAsk: seconds since this stream's last ask (< 0: never asked)
	// Round 12 (ragdoll.md "Blend and sync, round 12"): a knock-down that finds the engine getting him up (knock state 5 or 6,
	// the last knock's get-up still playing) is asked for too. It used to count as "the engine has him" and was driven with the
	// engine in its get-up: the engine never took the new fall (it waits in 5 while the ragdoll is in the world, +0x686D80), so
	// it stayed in 5 for many seconds in every game, the hold ran its 20 s, and the pose check judged 0 frames ("engine up early"
	// on every frame: sim-ragdoll-kept, -knock-scaled). KnockExplosion (+0x686920) takes an actor in any knock state to the lead-in.
	// a_reask: ReaskAfter
	inline Engine EngineRagdoll(bool a_inWorld, bool a_dead, int a_ks, double a_sinceAsk, double a_reask = kReask)
	{
		if (a_dead || Down(a_ks) || LeadIn(a_ks)) {
			return a_inWorld ? Engine::kDrive : Engine::kWait;
		}
		return (a_sinceAsk < 0.0 || a_sinceAsk >= a_reask) ? Engine::kAsk : Engine::kWait;
	}

	// The hand-back hold (ragdoll.md "Blend and sync, round 12"): after the server's `end` the engine's get-up plays and the
	// puppet does not drive him until the hold ends. Every knocked body gets the hold, whatever its restraint (the attacker's
	// game had Orgnar in bleedout, not restrained, so it kept none and the puppet drove him from the get-up's first frame).
	// The hold ends by the server's word, read the same in every game: the server tick shown reaches the server's get-up end
	// (the `end`'s get-up field). The engine's knock state is not the rule (it stayed 5 for seconds). With no get-up field
	// (an older server, or a death) the engine's up (knock state 0) or kHoldLate, as before.
	constexpr double kHoldLate = 20.0;  // seconds: a safety stop only
	// a_dead: dead here; a_renderTick: the server tick this game shows now (< 0 none); a_getupEnd: the server's get-up end tick
	// (0 none); a_ks: the engine's knock state; a_held: seconds since the hold began
	inline bool HoldDone(bool a_dead, double a_renderTick, unsigned long long a_getupEnd, int a_ks, double a_held)
	{
		if (a_dead || a_held >= kHoldLate) {
			return true;
		}
		if (a_getupEnd > 0) {
			return a_renderTick >= 0.0 && a_renderTick >= static_cast<double>(a_getupEnd);
		}
		return a_ks == kNormal;
	}

	// The local kill's retries (KillHere): an actor the engine will not kill was killed again every frame (1350 calls a
	// minute, batch-1122-0204), then once a second (round 3). The body no longer waits on it (EngineRagdoll), so the
	// retries back off: 1, 2, 4, 8, 16, then every 30 s; a gap of kKillForget resets the count (a new death).
	constexpr double kKillForget = 120.0;  // seconds
	// seconds to wait after the a_tries-th kill (1-based) before the next
	inline double KillRetryAfter(int a_tries)
	{
		if (a_tries <= 0) {
			return 0.0;
		}
		return a_tries >= 6 ? 30.0 : static_cast<double>(1 << (a_tries - 1));
	}

	// mq-run round 229 (gate PlayerGetUp): OUR player left in a knock state. batch-1202-1135 (mqrun-13b and mqrun-14, Freya's game): from
	// the seed kit's `player.moveto 00046124` (all three games' players put on the one door marker, hers on top of the host's: root
	// z -6 over the porch's floor at -191, her HMD 32 m under her root 5 s later) her knock state was 5 (the get-up's start) at every
	// logged native for 42 minutes; it is 0.35-0.42 s in a get-up (round 16). Her root never moved under stick input (controls all on,
	// no seat, no furniture, no restraint), through Odahviing's flight and the landing (the spot itself was the host's height). The
	// engine only leaves 5 when the behaviour graph starts the clip, which hers never did. The rule: a living player whose knock state
	// is the same nonzero one for kPlayerStuckS (the down timer's 15 s plus the longest human clip, 5.67 s, and margin) is stuck: say so
	// (every kPlayerSayS), and ask the engine's own knock cycle again (a token PushActorAway on itself, as BrawlBodies asks for a
	// server knock-down) at most kPlayerTries times, kPlayerRetryS apart. Never while the server's knock-down holds this body (`held`).
	constexpr double kPlayerStuckS = 25.0;
	constexpr double kPlayerSayS = 10.0;
	constexpr double kPlayerRetryS = 30.0;
	constexpr int    kPlayerTries = 3;
	struct PlayerWatch
	{
		int    state = 0;
		double since = -1.0;   // this game's seconds when `state` began
		double said = -1.0;    // the last "stuck" line
		double tried = -1.0;   // the last ask
		int    tries = 0;      // asks in this stuck spell
	};
	enum class PlayerAct
	{
		kNone,
		kSay,     // log the stuck state (rate-limited)
		kGetUp,   // log it and ask the engine's knock cycle again
	};
	// a_ks: our player's knock state now; a_dead: dead or bleeding out (its own rules); a_held: the server's knock-down holds this body
	inline PlayerAct PlayerStep(PlayerWatch& a_w, int a_ks, bool a_dead, bool a_held, double a_now)
	{
		if (a_ks != a_w.state || a_w.since < 0.0) {
			a_w.state = a_ks;
			a_w.since = a_now;
			a_w.said = -1.0;
			if (a_ks == 0) {
				a_w.tries = 0;   // up again: the next spell starts afresh (a retry's own 5 -> 2 -> 1 ... keeps the count)
				a_w.tried = -1.0;
			}
			return PlayerAct::kNone;
		}
		if (a_ks == 0 || a_dead || a_held || a_now - a_w.since < kPlayerStuckS) {
			return PlayerAct::kNone;
		}
		if (a_w.tries < kPlayerTries && (a_w.tried < 0.0 || a_now - a_w.tried >= kPlayerRetryS)) {
			++a_w.tries;
			a_w.tried = a_now;
			a_w.said = a_now;
			return PlayerAct::kGetUp;
		}
		if (a_w.said < 0.0 || a_now - a_w.said >= kPlayerSayS) {
			a_w.said = a_now;
			return PlayerAct::kSay;
		}
		return PlayerAct::kNone;
	}
}
