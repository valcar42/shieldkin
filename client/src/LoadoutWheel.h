#pragma once

// The loadout wrist wheel (docs/design/loadouts.md section 3). Engine-free, like LoadoutRules.h: the game side turns the controllers into
// the plain numbers in `In`, this state machine decides what the wheel does, tools/test/test_loadout_rules.py runs it headless.
//
// The gesture, chosen so it does not clash with VRIK (installed; its gestures ride the thumbstick press, its 14 holsters include the
// forearms, and its compass shows when a palm points UP, vrik.ini hideCompass):
//   - a WATCH GLANCE opens it: the off-hand wrist is raised into view (within 60 cm, inside 40 degrees of where the headset looks), the
//     palm faces your own face and does NOT face up (that is VRIK's compass), the hand is open (no trigger: that is the middle-finger
//     gesture; no grip: that is a holster pull). Held 0.3 s, so passing a hand through the view does nothing.
//   - the wheel floats over the wrist, one segment per saved loadout, the first at 12 o'clock, clockwise. Each segment shows the loadout's
//     name and its main weapon (the game side draws it).
//   - SELECT by pointing (the main hand's fingertip over a segment, within a hand's breadth of the wheel's plane) or by a stick (the main
//     hand's by default: the off hand's stick walks). A haptic tick says the highlight moved.
//   - CONFIRM with a trigger pull (either hand). CANCEL by squeezing a grip, or by dropping the wrist (0.25 s).
//   - once used or cancelled it stays shut until the glance is released, so one look is one choice.

#include <algorithm>
#include <cmath>

namespace shieldkin::loadout_wheel
{
	constexpr float kPi = 3.14159265f;

	struct Glance
	{
		float distance{};        // headset to off-hand wrist, metres
		float viewAngleDeg{};    // between where the headset looks and the wrist
		float palmFaceDot{};     // palm normal . direction to the face (1: the palm looks at you)
		float palmUpDot{};       // palm normal . world up (1: palm up, VRIK's compass)
		bool  trigger{}, grip{};
	};

	inline bool IsGlance(const Glance& g)
	{
		return g.distance < 0.6f && g.viewAngleDeg < 40.0f && g.palmFaceDot > 0.6f && g.palmUpDot < 0.6f && !g.trigger && !g.grip;
	}

	// The segment under a point on the wheel's plane (x right, y up, centimetres from the centre), or -1 inside the dead centre / outside the rim.
	inline int SegmentAt(float x, float y, int count, float deadCm = 2.5f, float rimCm = 16.0f)
	{
		if (count <= 0) {
			return -1;
		}
		const float r = std::sqrt(x * x + y * y);
		if (r < deadCm || r > rimCm) {
			return -1;
		}
		float a = std::atan2(x, y);  // 0 at 12 o'clock, clockwise positive
		if (a < 0) {
			a += 2 * kPi;
		}
		const float seg = 2 * kPi / static_cast<float>(count);
		return static_cast<int>(std::floor((a + seg / 2) / seg)) % count;  // (segment 0 is centred on 12 o'clock)
	}

	// The centre of a segment on the wheel (for a bot that points at it, and for drawing).
	inline void SegmentCentre(int i, int count, float radiusCm, float& x, float& y)
	{
		const float a = 2 * kPi * static_cast<float>(i) / static_cast<float>(count);
		x = std::sin(a) * radiusCm;
		y = std::cos(a) * radiusCm;
	}

	struct In
	{
		float dt{};
		Glance glance;
		int   count{};              // segments (saved loadouts)
		bool  tipValid{};           // the main hand's fingertip is near the wheel
		float tipX{}, tipY{}, tipOff{};  // on the wheel's plane (cm) and off it (cm)
		float stickX{}, stickY{};   // the selecting stick
		bool  trigger{}, grip{};    // either hand
	};

	enum class Phase { kShut, kOpen, kLatched };

	struct Out
	{
		bool open{};
		int  highlight{ -1 };
		int  confirmed{ -1 };     // a segment was chosen this frame
		bool cancelled{};
		bool moved{};             // the highlight changed (a haptic tick)
	};

	class Wheel
	{
	public:
		float openDelay{ 0.3f }, closeDelay{ 0.25f }, tipReachCm{ 8.0f }, stickMin{ 0.55f }, dwell{ 0.0f };
		bool  stick{ true };

		Phase phase() const { return _phase; }

		Out Update(const In& in)
		{
			Out out;
			const bool looking = IsGlance(in.glance);
			switch (_phase) {
			case Phase::kShut:
				_t = looking ? _t + in.dt : 0.0f;
				if (_t >= openDelay && in.count > 0) {
					_phase = Phase::kOpen;
					_t = 0, _lost = 0, _hl = -1, _held = 0, _prevTrigger = in.trigger;
				}
				break;
			case Phase::kLatched:
				if (!looking) {
					_phase = Phase::kShut;
					_t = 0;
				}
				return out;
			default:
				break;
			}
			if (_phase != Phase::kOpen) {
				return out;
			}
			out.open = true;
			// losing the glance (the wrist dropped) closes it after a moment; a trigger pull or grip squeeze is not a glance (they are the controls)
			const bool wristUp = in.glance.distance < 0.7f && in.glance.palmUpDot < 0.75f;
			_lost = wristUp ? 0.0f : _lost + in.dt;
			if (_lost >= closeDelay) {
				Close(out, false);
				return out;
			}
			if (in.grip) {
				Close(out, true);
				return out;
			}
			int hl = -1;
			if (in.tipValid && std::fabs(in.tipOff) <= tipReachCm) {
				hl = SegmentAt(in.tipX, in.tipY, in.count);
			}
			if (hl < 0 && stick && std::sqrt(in.stickX * in.stickX + in.stickY * in.stickY) >= stickMin) {
				hl = SegmentAt(in.stickX * 10.0f, in.stickY * 10.0f, in.count, 0.0f, 100.0f);
			}
			if (hl != _hl) {
				out.moved = hl >= 0;
				_hl = hl;
				_held = 0;
			} else if (hl >= 0) {
				_held += in.dt;
			}
			out.highlight = _hl;
			const bool pulled = in.trigger && !_prevTrigger;
			_prevTrigger = in.trigger;
			if (_hl >= 0 && (pulled || (dwell > 0.0f && _held >= dwell))) {
				out.confirmed = _hl;
				Close(out, false);
				out.open = false;
			}
			return out;
		}

		// A game that goes into a menu or a load screen drops the wheel.
		void Reset()
		{
			_phase = Phase::kShut, _t = _lost = _held = 0, _hl = -1;
		}

	private:
		void Close(Out& out, bool cancelled)
		{
			_phase = Phase::kLatched;
			_hl = -1;
			out.open = false;
			out.cancelled = cancelled;
			out.highlight = -1;
		}
		Phase _phase{ Phase::kShut };
		float _t{}, _lost{}, _held{};
		int   _hl{ -1 };
		bool  _prevTrigger{};
	};
}
