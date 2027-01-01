#pragma once

// A test bot's senses, the same ones the simulator gives the bots it breeds (docs/design/bot-senses.md,
// tools/train/senses.py): sight (64x36 depth + labels from one eye), touch (collision rays round the body), the
// people and usable things nearby, the sounds playing, and the body's state. Written 18 times a second (the sim's
// decision rate, tools/train/timing.py; the sight image 6 times, ~2 writes old) to
// Data/SKSE/Plugins/ShieldKin-senses[-<name>].bin (layout in Senses.cpp; read by tools/linux/brain_play.py).
// Sight and touch are Havok ray casts against the game's collision world (the GPU depth target isn't read back).
namespace shieldkin::senses
{
	void Start();               // after data loaded: on for a named test player, or [Test] Senses=1 (default: as Eyes)
	void Update(float a_delta);  // every frame (main thread): a slice of the image's rays; the frame written at kHz
}
