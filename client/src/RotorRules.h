#pragma once

// (r1000, 12-24) When this game turns a puzzle ring or pillar to the face the server told (engine-free: client/test/rotor_rules_test.cpp).
// Doors.cpp Apply makes the turn (arbitration::ActivateAsTold: one face on, by the ring's own script, about 3 s of animation).
//
// The one who pressed sees what everyone sees: the server's face. Before, three rules from when the presser's own engine turned the ring
// kept it still on that screen (dev/r994d, 24 Dec, replay r992j-grants, the claw door, all three pressers): our own use erased the told
// face still waiting here (a second press 0.4-0.6 s after the first, refused by the server as busy, erased the first one's answer and
// nothing told it again); every told face waited 1.5 s from its arrival, not from the ring's load; and the second face of a told pair
// waited 5 s after a first turn that had worked.

#include <algorithm>
#include <optional>

namespace shieldkin::rotorrules
{
	constexpr double kSetup = 1.5;     // after its 3D loads: the script's own setup (OnCellLoad) puts it in its placed face first
	constexpr double kGap = 2.5;       // a try that moved nothing is made again after this, doubling to kGap * 8
	constexpr int    kMaxTries = 8;    // that moved nothing: held until it loads again (as Doors.cpp has it for every told state)
	constexpr int    kMaxTurns = 10;   // turns that moved it and never met the told face (a face it has not got; a script has at most 9)
	constexpr double kStuck = 8.0;     // its door has opened and it has been "turning" this long: a bound well past a turn, not a rule of the game

	// Does our own player's use drop the told state waiting for the thing used? A door: yes (our use is newer). A ring, a pillar or a keyhole
	// whose press goes to the server as input: no, the server's word is the only one there is.
	inline bool OwnUseDrops(bool a_gate, bool a_puzzle, bool a_pressIsInput) { return !(a_gate && a_puzzle && a_pressIsInput); }

	// (r1005) Is a keyhole's Solved the server's to tell, so this game tells the others nothing of it? While its press goes to the server as
	// input: yes, the server's script solves it and every game is told its fact ([Experimental] SolvedByWord=0: told by the presser's game too).
	inline bool SolvedIsServers(bool a_gate, bool a_pressIsInput) { return a_gate && a_pressIsInput; }

	struct Walk
	{
		int    tries = 0;            // since it last moved
		int    turns = 0;            // that moved it, for this told face
		int    at = -1;              // the face it showed at the last try
		double tried = -1e9;
		double turningSince = -1.0;  // (-1: it rests)
		bool   parked = false;
	};

	struct See
	{
		double                now = 0.0;
		int                   face = 0;
		bool                  rests = false;    // (its script is in a face's state, not `busy`)
		std::optional<double> loadedFor;        // s since its 3D loaded here (none: before this game saw it load, so long ago)
		bool                  opened = false;   // the server's fact for it is the open door's animation
	};

	enum class Do
	{
		kWait,
		kTurn,  // one face on, now
		kPark,  // held until it loads again (said once)
		kDrop   // its door opened over the turn: the turn's end never comes in this load
	};

	// Another told face for a ring already being turned: the last try stays known (made a frame ago, its script may not have run yet: turned
	// again at once it would be two activations for one face).
	inline void Retold(Walk& a_w)
	{
		a_w.turns = 0;
		if (a_w.parked) {
			a_w = Walk{};
		}
	}

	// Asked each frame while the ring does not show (resting) the told face.
	inline Do Next(Walk& a_w, const See& a_s)
	{
		if (!a_s.rests) {
			if (a_w.turningSince < 0.0) {
				a_w.turningSince = a_s.now;
			}
			return a_s.opened && a_s.now - a_w.turningSince >= kStuck ? Do::kDrop : Do::kWait;
		}
		a_w.turningSince = -1.0;
		if (a_w.parked || (a_s.loadedFor && *a_s.loadedFor < kSetup)) {
			return Do::kWait;
		}
		if (a_w.tries > 0) {
			if (a_s.face != a_w.at) {  // (the last try moved it: the next face at once)
				a_w.tries = 0;
				if (++a_w.turns >= kMaxTurns) {
					a_w.parked = true;
					return Do::kPark;
				}
			} else if (a_s.now - a_w.tried < kGap * (1 << (std::min)(a_w.tries - 1, 3))) {
				return Do::kWait;
			}
		}
		if (++a_w.tries > kMaxTries) {
			a_w.parked = true;
			return Do::kPark;
		}
		a_w.tried = a_s.now, a_w.at = a_s.face;
		return Do::kTurn;
	}
}
