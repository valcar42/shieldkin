#pragma once
// Snapshot interpolation for replicas. This is the *view* side: clients run it, the server never
// does (docs/design/npc-authority.md, "Model and view"). Engine-free so it is unit-testable.
//
// Replicas are rendered kDelay behind the newest snapshot, interpolating between the two
// snapshots that bracket render time. Timing comes from the sender's tick, not arrival time, so
// network jitter never reaches the screen. Brief gaps are extrapolated (bounded), then held.

#include "sk/net/Protocol.h"

#include <algorithm>
#include <cmath>
#include <deque>

namespace sk::net
{
	inline constexpr float kPoseHz = 45.0f;  // sender sample rate; Pose::tick counts these

	inline float WrapAngle(float a)
	{
		return std::remainder(a, 6.2831853f);  // -> [-pi, pi]
	}

	inline float LerpAngle(float a, float b, float t)
	{
		return a + WrapAngle(b - a) * t;  // shortest arc
	}

	inline Vec3 Lerp(Vec3 a, Vec3 b, float t)
	{
		return { a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t, a.z + (b.z - a.z) * t };
	}

	inline Quat Nlerp(Quat a, Quat b, float t)
	{
		if (a.x * b.x + a.y * b.y + a.z * b.z + a.w * b.w < 0.0f) {
			b = { -b.x, -b.y, -b.z, -b.w };  // same rotation, shortest path
		}
		Quat        q{ a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t, a.z + (b.z - a.z) * t, a.w + (b.w - a.w) * t };
		const float n = std::sqrt(q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w);
		return n > 0.0f ? Quat{ q.x / n, q.y / n, q.z / n, q.w / n } : a;
	}

	// Rotates v by unit quaternion q (Skyrim: +Y forward, +Z up, heading h faces (sin h, cos h)).
	inline Vec3 Rotate(const Quat& q, const Vec3& v)
	{
		// v' = v + 2w(u x v) + 2 u x (u x v), u = (x, y, z)
		const float cx = q.y * v.z - q.z * v.y, cy = q.z * v.x - q.x * v.z, cz = q.x * v.y - q.y * v.x;
		const float dx = q.y * cz - q.z * cy, dy = q.z * cx - q.x * cz, dz = q.x * cy - q.y * cx;
		return { v.x + 2.0f * (q.w * cx + dx), v.y + 2.0f * (q.w * cy + dy), v.z + 2.0f * (q.w * cz + dz) };
	}

	// Skyrim heading h is clockwise from +Y (north): forward = (sin h, cos h), right = (cos h, -sin h).
	// Body-local frame: +x right, +y forward, +z up.
	inline Vec3 ToLocal(const Vec3& d, float h)  // world offset -> body-local
	{
		const float c = std::cos(h), s = std::sin(h);
		return { d.x * c - d.y * s, d.x * s + d.y * c, d.z };
	}

	inline Vec3 ToWorld(const Vec3& l, float h)  // body-local -> world offset
	{
		const float c = std::cos(h), s = std::sin(h);
		return { l.x * c + l.y * s, -l.x * s + l.y * c, l.z };
	}

	inline Transform Lerp(const Transform& a, const Transform& b, float t)
	{
		return { Lerp(a.pos, b.pos, t), Nlerp(a.rot, b.rot, t) };
	}

	// (r769, [Experimental] PuppetTeleportSnap; r767's finding, build 440 batch-1216-0922) A step between two snapshots that no actor walks,
	// runs or flies in the time between their ticks is a teleport (a story MoveTo, a restore, a region handing the actor to another of
	// the server's streams). The engine has no teleport rule of its own for a moved actor that this could follow, so the bound is the
	// fastest translation any movement type in the game's data allows: Dragon_Flying_MT (MOVT 0001BCFA) forward run 7400 units a second
	// (docs/re/AI.md 24.1; the fastest on the ground is Deer_Default_MT 833, a person's sprint NPC_Sprinting_MT 500), over the time between
	// the two ticks (45 Hz), plus one tick of that speed for a stamp's rounding (164, rounded up: the server stamps its 15 Hz batches with
	// floor(now x 45), so a 3-tick interval can read 2). Irileth's 14,427 units from Whiterun's gate to the fort came in one or two ticks
	// (649,215 / 324,607 units a second, 88 and 44 times the bound); a walk at any of the game's speeds is never one.
	inline constexpr float kTeleportSpeed = 7400.0f;  // units a second
	inline constexpr float kTeleportSlack = 256.0f;   // units

	// (r772) Two snapshots a game holds side by side are not always two of the sender's batches in a row: a stall, a burst of loss or
	// the buffer's restart leaves a gap, and over a gap of 2.1 s the fort is "only" 6,834 units a second from the gate, under r769's 7400
	// (build 442's unit suite: the far side came out of a stall before the stalled batches, a game glided Irileth through the line, and in
	// longer draws her copy flew frame by frame, each step under PlaceRule's kStepMax, to the fort: out of the loaded area). So the bound
	// is r769's for one step of the sender's stream (a batch every 4 steps of the server's 54 Hz loop: 3.33 ticks, stamped 3 or 4; a
	// hand-over's 1 or 2), and only the fastest ground motion for the rest of the time between: Deer_Default_MT's forward run, 833 units a
	// second (movement.txt; NPC_Sprinting_MT 500, Horse_Sprint_MT 600). No ground actor's real motion is a teleport at any gap; an actor
	// the server flies (a_flies) keeps the fastest flight for the whole time, as r769.
	inline constexpr float         kGroundSpeed = 833.0f;    // units a second
	inline constexpr std::uint32_t kStreamStepTicks = 4;     // one step of the sender's stream

	// The farthest real motion goes in a_ticks (r772; r769: kTeleportSlack + kTeleportSpeed x the time, for every gap)
	inline float TeleportReach(std::uint32_t a_ticks, bool a_flies = false)
	{
		const std::uint32_t first = (std::min)(a_ticks, kStreamStepTicks);
		return kTeleportSlack + kTeleportSpeed * (static_cast<float>(first) / kPoseHz) +
		       (a_flies ? kTeleportSpeed : kGroundSpeed) * (static_cast<float>(a_ticks - first) / kPoseHz);
	}

	// Whether the step from a to b (b's tick later than a's) is a teleport: farther than TeleportReach of their ticks' time.
	inline bool IsTeleport(const Pose& a_from, const Pose& a_to, bool a_flies = false)
	{
		const float dx = a_to.rootPos.x - a_from.rootPos.x, dy = a_to.rootPos.y - a_from.rootPos.y, dz = a_to.rootPos.z - a_from.rootPos.z;
		const float reach = TeleportReach(a_to.tick - a_from.tick, a_flies);
		return dx * dx + dy * dy + dz * dz > reach * reach;
	}

	struct Sampled
	{
		Pose pose;
		Vec3 velocity;  // root velocity, world units per second
		bool extrapolated{ false };
		// (r769, a buffer that snaps teleports) the newest teleport the render time has crossed: its far side's tick (0: none crossed since
		// the buffer began), its near side (the sender's last pose before it) and far side, and how long ago in render time (seconds)
		std::uint32_t jumpTick{ 0 };
		Pose          jumpFrom{}, jumpTo{};
		double        jumpAgo{ 0.0 };
		// (r772) which jump (0: none; a new one, never a jump already reported, gets the next number). The same jump keeps its number when a
		// batch that came late gives it a nearer near side (jumpFrom: the sender's own last place before it, once this game has it) or an
		// earlier far side.
		std::uint32_t jumpId{ 0 };
	};

	class SnapshotBuffer
	{
	public:
		static constexpr double kDelay = 0.100;           // default render delay behind the newest snapshot
		static constexpr double kMaxExtrapolate = 0.250;  // then hold the last pose
		static constexpr std::size_t kKeep = 64;          // ~1.4 s at 45 Hz

		// (r772) the snapping buffer's track: the sender's places as they came, in tick order, kept through the render's own restarts
		static constexpr std::size_t   kTrackKeep = 96;       // ~7 s of a 13.5 Hz stream
		static constexpr std::uint32_t kTrackSpan = 45 * 30;  // a pose this far from the track's newest, either way: another timeline

		// a_snapTeleports (r769, [Experimental] PuppetTeleportSnap for the NPC puppets, Npcs.cpp): a step that IsTeleport is shown as a jump,
		// never interpolated: the near side until the render time reaches the far side's tick, then the far side; the velocity there is
		// the real motion beside the jump (the step before the near side, the step after the far side; 0 if none), never the jump's; past
		// the newest snapshot nothing is extrapolated from a jump. Off: every step is interpolated and extrapolated as before.
		// (r772) With it the jumps are found on the track, not on the snapshots the render holds: the render restarts when a batch more
		// than a second older than its newest comes (a stall's burst, released with jitter, does it several times over: build 442's
		// failing draw restarted eight times), and the batches it dropped, the jump's near side among them, are still on the track. A step
		// of the render that holds a jump of the track is a jump; a jump the render time crossed is never crossed back: a sample from
		// before it (a restarted render plays the sender's older places again) is the far side, still.
		explicit SnapshotBuffer(double a_delay = kDelay, bool a_snapTeleports = false) :
			_delay(a_delay), _snap(a_snapTeleports) {}

		// a_recv: local arrival time in seconds (any monotonic clock).
		void Push(const Pose& a_pose, double a_recv)
		{
			if (_snap) {
				Track(a_pose);  // (r772: before the render's restart below, which the track does not follow)
			}
			if (!_snaps.empty() && (a_pose.tick + static_cast<std::uint32_t>(kPoseHz) < _snaps.back().tick ||
			                           a_pose.tick > _snaps.back().tick + static_cast<std::uint32_t>(kPoseHz) * 30)) {
				Restart();  // sender restarted (tick went backwards by > 1 s), or its ticks moved to another timeline (the shared clock: a jump of
				            // more than 30 s; a real 30 s silence, a long load, loses nothing by starting over)
			}
			const double off = a_recv - a_pose.tick / kPoseHz;
			// Target clock offset = fastest observed path; creeps up slowly so route/clock drift recovers.
			if (!_haveOffset) {
				_offset = _target = off;
				_haveOffset = true;
			} else {
				_target = (std::min)(off, _target + 0.0005);
			}
			auto it = _snaps.end();
			while (it != _snaps.begin() && std::prev(it)->tick > a_pose.tick) {
				--it;
			}
			if (it != _snaps.begin() && std::prev(it)->tick == a_pose.tick) {
				return;  // duplicate
			}
			_snaps.insert(it, a_pose);
			while (_snaps.size() > kKeep) {
				_snaps.pop_front();
			}
		}

		[[nodiscard]] bool Empty() const { return _snaps.empty(); }
		[[nodiscard]] const Pose& Newest() const { return _snaps.back(); }
		[[nodiscard]] bool SnapsTeleports() const { return _snap; }

		// Another authority's stream (Npcs.cpp: the server's world or an owner game's wall): everything forgotten, the track and its jump too
		void Reset()
		{
			Restart();
			_track.clear();
			_haveJump = false;
			_haveScanned = false;
		}

		// a_now: same clock as Push, non-decreasing. Requires !Empty(). a_flies (r772, snapping only): the sender flies this actor (the
		// server's `shieldkin.npc fly`): its steps over a gap may be the fastest flight, not only the ground's (TeleportReach).
		[[nodiscard]] Sampled Sample(double a_now, bool a_flies = false)
		{
			// Ease the render clock towards the target offset at <= 1% time warp: offset changes
			// never jump the replica (invisible), they just play it marginally faster or slower.
			const double dt = _haveNow ? (std::max)(0.0, a_now - _lastNow) : 0.0;
			_offset += std::clamp(_target - _offset, -0.01 * dt, 0.01 * dt);
			_lastNow = a_now;
			_haveNow = true;
			const double t = (a_now - _offset - _delay) * kPoseHz;  // render time in sender ticks
			Sampled      s;
			if (!_snap) {
				Render(s, t);
				return s;
			}
			_flies = a_flies;
			NoteJumps(t);
			Render(s, t);
			if (_haveJump) {
				s.jumpTick = _jumpTo.tick;
				s.jumpFrom = _jumpFrom;
				s.jumpTo = _jumpTo;
				s.jumpAgo = (t - _jumpTo.tick) / kPoseHz;
				s.jumpId = _jumpId;
				if (s.pose.tick < _jumpTo.tick) {
					s.pose = _jumpTo;  // (r772) never back across a crossed jump: the sender's place is its far side, still
					s.velocity = {};
				}
			}
			return s;
		}

	private:
		// A place on the track (the parts of a pose a jump needs: a puppet's stream carries no more)
		struct Mark
		{
			std::uint32_t tick, space;
			Vec3          at;
			float         yaw;
		};

		static Pose PoseOf(const Mark& a_m)
		{
			Pose p;
			p.tick = a_m.tick;
			p.space = a_m.space;
			p.rootPos = a_m.at;
			p.rootYaw = a_m.yaw;
			return p;
		}

		bool Jumps(const Mark& a, const Mark& b) const { return IsTeleport(PoseOf(a), PoseOf(b), _flies); }

		// The render's restart: its snapshots and clock, never the track
		void Restart()
		{
			_snaps.clear();
			_haveOffset = false;
			_haveNow = false;
		}

		void Render(Sampled& s, double t) const
		{
			if (_snaps.size() == 1 || t <= _snaps.front().tick) {
				s.pose = t <= _snaps.front().tick ? _snaps.front() : _snaps.back();
				if (_snap && t < _snaps.front().tick) {
					// (r772) nothing rendered holds the render time yet (a restart in a stall's burst kept only later batches): never the far
					// side of a jump the render time has not reached (shown early, then the near side when the older batches land, then the
					// far side again); the track's place at the render time instead
					std::size_t i = _track.size();
					while (i > 0 && _track[i - 1].tick > t) {
						--i;
					}
					if (i > 0 && JumpBetween(PoseOf(_track[i - 1]), _snaps.front())) {
						s.pose = PoseOf(_track[i - 1]);
					}
				}
				return;
			}
			for (std::size_t i = 1; i < _snaps.size(); ++i) {
				const Pose& a = _snaps[i - 1];
				const Pose& b = _snaps[i];
				if (t <= b.tick) {
					if (_snap && JumpBetween(a, b)) {
						// (r769) no point between the two sides is ever shown, and the jump's speed is never the body's
						const bool farSide = t >= b.tick;  // (not `far`: an empty macro in the Windows headers)
						s.pose = farSide ? b : a;
						s.velocity = farSide ? RealVelocity(i, i + 1) : (i >= 2 ? RealVelocity(i - 2, i - 1) : Vec3{});
						return;
					}
					s.pose = Blend(a, b, static_cast<float>((t - a.tick) / (b.tick - a.tick)));
					s.velocity = Velocity(a, b);
					return;
				}
			}
			// Past the newest snapshot: extrapolate along the last velocity, bounded.
			const Pose& a = _snaps[_snaps.size() - 2];
			const Pose& b = _snaps.back();
			if (_snap && JumpBetween(a, b)) {
				s.pose = b;  // (r769) held at the far side: no motion is known there yet, and the jump's is none
				s.extrapolated = true;
				return;
			}
			const double ahead = (std::min)((t - b.tick) / kPoseHz, kMaxExtrapolate);
			s.velocity = Velocity(a, b);
			s.pose = b;
			s.pose.rootPos = Lerp(b.rootPos, Vec3{ b.rootPos.x + s.velocity.x, b.rootPos.y + s.velocity.y, b.rootPos.z + s.velocity.z },
				static_cast<float>(ahead));
			s.extrapolated = true;
			if ((t - b.tick) / kPoseHz > kMaxExtrapolate) {
				s.velocity = {};  // held: the body stops instead of walking off
			}
		}

		static Pose Blend(const Pose& a, const Pose& b, float f)
		{
			Pose p = b;
			p.rootPos = Lerp(a.rootPos, b.rootPos, f);
			p.rootYaw = LerpAngle(a.rootYaw, b.rootYaw, f);
			p.hmd = Lerp(a.hmd, b.hmd, f);
			p.left = Lerp(a.left, b.left, f);
			p.right = Lerp(a.right, b.right, f);
			for (std::size_t i = 0; i < p.fingers.size(); ++i) {
				p.fingers[i] = static_cast<std::uint8_t>(std::lround(a.fingers[i] + (b.fingers[i] - a.fingers[i]) * f));
			}
			return p;
		}

		static Vec3 Velocity(const Pose& a, const Pose& b)
		{
			const float dt = static_cast<float>(b.tick - a.tick) / kPoseHz;
			return dt > 0.0f ? Vec3{ (b.rootPos.x - a.rootPos.x) / dt, (b.rootPos.y - a.rootPos.y) / dt, (b.rootPos.z - a.rootPos.z) / dt } : Vec3{};
		}

		// (r769) the velocity of the step from snapshot j to k when both exist and the step is real motion, else none
		Vec3 RealVelocity(std::size_t j, std::size_t k) const
		{
			if (k >= _snaps.size() || JumpBetween(_snaps[j], _snaps[k])) {
				return {};
			}
			return Velocity(_snaps[j], _snaps[k]);
		}

		// (r772) Whether the render's step from a to b holds a jump: the track's own steps between them when the track has a (it has every
		// batch that came, the ones the render dropped in a restart too), else the step itself
		bool JumpBetween(const Pose& a, const Pose& b) const
		{
			std::size_t i = _track.size();
			while (i > 0 && _track[i - 1].tick > a.tick) {
				--i;
			}
			if (i == 0 || _track[i - 1].tick != a.tick) {
				return IsTeleport(a, b, _flies);
			}
			for (; i < _track.size() && _track[i].tick <= b.tick; ++i) {
				if (Jumps(_track[i - 1], _track[i])) {
					return true;
				}
			}
			return false;
		}

		// (r772) A pose onto the track, in tick order. One far from the track's newest (another timeline: the sender restarted long after,
		// or its ticks moved) starts it over. One that lands in the part the render time already reached (it came late: reordered, out of a
		// stall's burst) splits a step that was looked at: its two new steps are looked at now.
		void Track(const Pose& a_pose)
		{
			if (!_track.empty() && (a_pose.tick + kTrackSpan < _track.back().tick || a_pose.tick > _track.back().tick + kTrackSpan)) {
				_track.clear();
				_haveJump = false;
				_haveScanned = false;
			}
			auto it = _track.end();
			while (it != _track.begin() && std::prev(it)->tick > a_pose.tick) {
				--it;
			}
			if (it != _track.begin() && std::prev(it)->tick == a_pose.tick) {
				return;  // duplicate
			}
			// (two statements: the insert first. In one expression begin() may be read before the insert moves it (an insert into a deque's
			// front half does): GCC 13 on the PC did, and the index was garbage)
			const auto  at = _track.insert(it, Mark{ a_pose.tick, a_pose.space, a_pose.rootPos, a_pose.rootYaw });
			std::size_t i = static_cast<std::size_t>(at - _track.begin());
			while (_track.size() > kTrackKeep) {
				_track.pop_front();
				if (i == 0) {
					return;  // (older than all the track keeps)
				}
				--i;
			}
			if (!_haveScanned || a_pose.tick > _scanned) {
				return;  // (not reached yet: NoteJumps looks at its steps when the render time reaches them)
			}
			// the newer of its two steps first: the jump is the newest one
			if (i + 1 < _track.size() && _track[i + 1].tick <= _scanned && Jumps(_track[i], _track[i + 1])) {
				Note(i + 1);
			} else if (i >= 1 && Jumps(_track[i - 1], _track[i])) {
				Note(i);
			}
		}

		// (r772) A jump at the track's step (j - 1, j), reached by the render time. The newest such jump is the one reported: a new jump gets
		// the next number; the reported one's own step seen with more of its batches (they overlap: a nearer near side or an earlier far
		// side that came late) keeps its number; an older one is history.
		void Note(std::size_t j)
		{
			const Mark& n = _track[j - 1];
			const Mark& f = _track[j];
			if (_haveJump && f.tick <= _jumpFrom.tick) {
				return;
			}
			if (_haveJump && n.tick < _jumpTo.tick) {
				if (n.tick > _jumpFrom.tick) {
					_jumpFrom = PoseOf(n);
				}
				if (f.tick < _jumpTo.tick) {
					_jumpTo = PoseOf(f);
				}
				return;
			}
			_haveJump = true;
			++_jumpId;
			_jumpFrom = PoseOf(n);
			_jumpTo = PoseOf(f);
		}

		// (r769; r772: on the track) Records the newest jump among the track's steps the render time t has reached since the last call (a step
		// is reached when t reaches its far side's tick); a late pose's steps are looked at when it comes (Track).
		void NoteJumps(double t)
		{
			std::size_t k = _track.size();
			while (k > 1 && _track[k - 1].tick > t) {
				--k;  // (steps not reached yet)
			}
			if (k < 2) {
				return;
			}
			const std::uint32_t newest = _track[k - 1].tick;
			if (_haveScanned && newest <= _scanned) {
				return;
			}
			for (std::size_t i = k - 1; i >= 1 && (!_haveScanned || _track[i].tick > _scanned); --i) {
				if (Jumps(_track[i - 1], _track[i])) {
					Note(i);
					break;  // (the newest one: older ones in the same call are history)
				}
			}
			_scanned = newest;
			_haveScanned = true;
		}

		double           _delay;
		std::deque<Pose> _snaps;
		double           _offset{ 0.0 };  // what rendering uses (eased)
		double           _target{ 0.0 };  // fastest-path estimate
		bool             _haveOffset{ false };
		double           _lastNow{ 0.0 };
		bool             _haveNow{ false };
		bool             _snap{ false };       // (r769) teleports shown as jumps
		bool             _flies{ false };      // (r772) the sender flies it (the last Sample's)
		std::deque<Mark> _track;               // (r772) the stream as it came, through the render's restarts (snapping only)
		bool             _haveJump{ false };   // (r769) a teleport crossed since the buffer began (or its last Reset)
		Pose             _jumpFrom{}, _jumpTo{};
		std::uint32_t    _jumpId{ 0 };         // (r772) the reported jump's number (never reused: a Reset's next jump gets a new one)
		std::uint32_t    _scanned{ 0 };        // (r769) the newest far-side tick NoteJumps has looked at
		bool             _haveScanned{ false };
	};

	// Corrections without pops (docs/design/delivery.md "Rollback, scoped honestly" (c)). When late data arrives and disagrees with what was
	// extrapolated, the sampled root jumps; shown raw, the body pops. The corrector keeps the difference between what it showed and what
	// the buffer now says as an error, and lets it decay (exponentially, time constant kTau) instead of jumping. A jump larger than kSnap is a
	// teleport (a load door, a MoveTo): shown at once.
	class Corrector
	{
	public:
		static constexpr double kTau = 0.10;     // seconds: ~95% of an error is gone in 0.3 s
		static constexpr float  kSnap = 512.0f;  // units: beyond this, snap

		// The sampled root position this frame (and its velocity) -> the position to show.
		Vec3 Apply(const Vec3& a_sampled, const Vec3& a_velocity, double a_now)
		{
			if (!_have) {
				_have = true;
				_last = a_sampled;
				_lastNow = a_now;
				_err = {};
				return a_sampled;
			}
			const float dt = static_cast<float>((std::max)(0.0, a_now - _lastNow));
			// where the sample should be now if nothing had been corrected: last sample moved on by its velocity
			const Vec3 expected{ _last.x + _lastVel.x * dt, _last.y + _lastVel.y * dt, _last.z + _lastVel.z * dt };
			const Vec3 jump{ a_sampled.x - expected.x, a_sampled.y - expected.y, a_sampled.z - expected.z };
			const float jumpLen = std::sqrt(jump.x * jump.x + jump.y * jump.y + jump.z * jump.z);
			if (jumpLen > kSnap) {
				_err = {};  // a teleport
			} else {
				_err = { _err.x - jump.x, _err.y - jump.y, _err.z - jump.z };  // absorb the jump ...
			}
			const float k = static_cast<float>(std::exp(-dt / kTau));  // ... and let the error decay
			_err = { _err.x * k, _err.y * k, _err.z * k };
			_last = a_sampled;
			_lastVel = a_velocity;
			_lastNow = a_now;
			return { a_sampled.x + _err.x, a_sampled.y + _err.y, a_sampled.z + _err.z };
		}

		// (r772) A Reset is a fresh corrector: the last velocity goes too. Kept, the first frame after it expected the copy to have moved on
		// from the new place at the old one's speed (a jump's far side: 5 units past it in the next frame, eased back over 0.3 s) (called
		// only for a jump, Npcs.cpp: PuppetTeleportSnap)
		void Reset()
		{
			_have = false;
			_lastVel = {};
		}
		[[nodiscard]] float ErrorLength() const { return std::sqrt(_err.x * _err.x + _err.y * _err.y + _err.z * _err.z); }

	private:
		Vec3   _last{}, _lastVel{}, _err{};
		double _lastNow{ 0.0 };
		bool   _have{ false };
	};
}
