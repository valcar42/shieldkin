#pragma once
// The engine-free rules of two gym words (round 519; Gym.cpp `!gym jump`, `!gym quicksave`), tested by client/test/gym_words_test.cpp.
//
// Why words and not keys: a key sent with xdotool needs the game window's focus, and three games share one X display. The focus race made the
// jump key's lag vary from 0.08 to 0.65 s and lost a runner's F5 (out/reports/r517/NOTES.md). Each game reads its own command file, so a word
// needs no focus. The words hand the engine the same input a person's key hands it (a ButtonEvent for the user event into its own handler),
// so the jump's height and timing and the save's path are the game's.
#include <cstdint>

namespace shieldkin::gymwords
{
	// What a person's jump key meets before the jump handler acts on it.
	struct JumpState
	{
		bool player = false;      // the player exists
		bool handler = false;     // PlayerControls' jump handler exists
		bool menuPaused = false;  // a menu that pauses the game is open (the key goes to the menu, not the player)
		bool controlsOn = false;  // ControlMap's jumping control is on (the engine turns it off in scenes, furniture, the vote hold)
		bool midair = false;      // the player is in the air (a jump only leaves the ground)
	};

	// nullptr: the jump goes to the engine's handler; else why it does not (logged `gym: jump: refused (<why>)`).
	inline const char* JumpRefusal(const JumpState& a_s)
	{
		if (!a_s.player) {
			return "no player";
		}
		if (!a_s.handler) {
			return "no jump handler";
		}
		if (a_s.menuPaused) {
			return "a menu pauses the game";
		}
		if (!a_s.controlsOn) {
			return "the jump control is off";
		}
		if (a_s.midair) {
			return "in the air";
		}
		return nullptr;
	}

	// The words this client understands beyond the older set: the eyes' "gym" object carries them as "words", and a pilot or the runner uses
	// a word only when it is listed (an older client: the keyboard key, under tools/linux/keyboard.py's lock). "jump-button" (r729): the jump
	// word reaches the jump BUTTON's handler, so a get-out's jump needs no keyboard key (tools/linux/brain_play.py escape_jump). On every game
	// since r732: on Skyrim SE/AE CommonLib's ProcessButton is that slot; on Skyrim VR the word goes to JumpHandler's vtable slot 6, the
	// button's (r676/r686; ProcessButton is slot 4 there, the right stick's jump, which a ButtonEvent never reaches). [Experimental]
	// JumpSlotFix, the gate between the two VR paths, is gone. Measured with it on (2026-12-13): 323 of 464 presses off the ground within 3
	// frames (batch-1213-1422) and 1448 of 1710 in leg 03 (batch-1213-2003); with ProcessButton on VR, 21 of 6135 (out/reports/r729, r732).
	inline const char* WordsJson() { return "[\"jump\",\"quicksave\",\"jump-button\"]"; }

	// A save the engine reports (SKSE kSaveGame) answers a `!gym quicksave` made at most this long before it.
	inline constexpr std::int64_t kQuicksaveWindowMs = 30000;
	inline bool SaveIsOurs(std::int64_t a_requestedMs, std::int64_t a_savedMs)
	{
		return a_requestedMs > 0 && a_savedMs >= a_requestedMs && a_savedMs - a_requestedMs <= kQuicksaveWindowMs;
	}
}
