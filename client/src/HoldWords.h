#pragma once

#include <cstddef>
#include <cstdint>
#include <string_view>

// (r1052, 12-26, [Experimental] HoldIsOurs) A word of the server's story about a character the server runs, and this game's own hold of it.
//
// The hold: the engine's restraint (life state 6), DoNothing in the package slots, and for one away from here the engine's AI bit
// (Npcs.cpp HoldStill, HoldAi). The engine has one restraint flag, so the story's SetRestrained(false) for Sahloknir (MQ106, FXDragonMoundScript),
// run by Quests.cpp on the puppet, took off OUR restraint: all three games' engines had the dragon until the next pass (s120-game-*.log,
// 02:06:17.523 the call, .554 "was not held here (life state 0 ...)").
//
// The rule: the hold is the client's alone. What the story says of a character's restraint or mind is the server's fact (its simulation acts on
// it) and is noted here (Replica.h NoteStoryRestraint, NoteStoryAi), never an engine call. A word the player must SEE and that ends the hold inside
// the engine (a Resurrect) is run with the mind guards holding the character from before the call until a pass has restrained it again.
// A word that is not on the list is not run on a held character, and says so: tools/test/test_hold_words.py fails until it is classified.
//
// No engine types. Run by tools/test/test_hold_words.py (client/test/hold_words_test.cpp). What the engine does: docs/re/AI.md 26, 28, 34, 39, 40.
namespace shieldkin::holdwords
{
	enum class Word : std::uint8_t
	{
		kPlain,     // touches no part of the hold: run as it is
		kGuarded,   // would start this engine's mind, a fight, a fall or a new process: refused or held where the engine does it (`why`)
		kShown,     // seen by the player, and ends the hold inside the engine: run with the mind guards holding, restrained again after it
		kAiBit,     // EnableAI: run, except the one that would undo our own hold of a character away from here
		kServers,   // writes the hold's own flag: the server's fact, never an engine call
		kUnlisted   // nobody has said: not run on a held character
	};

	struct Entry
	{
		std::string_view name;  // lower case
		Word             word;
		std::string_view why;
	};

	// By native, lower case. A death (Kill) is the server's own decision and a dead body is held by nobody.
	inline constexpr Entry kWords[] = {
		// the hold's own flag
		{ "actor.setrestrained", Word::kServers, "SetLifeState 6 / 0 (AI.md 26)" },
		{ "actor.setunconscious", Word::kServers, "life state 3 / 0 in 6's place (by its name, not decompiled)" },
		// (the list that may only shrink: what still reaches the engine and touches the hold)
		{ "actor.enableai", Word::kAiBit, "kProcessMe, the bit HoldAi clears" },
		{ "actor.resurrect", Word::kShown, "clears the actor state (AI.md 39)" },
		{ "actor.setrace", Word::kShown, "SwitchRace clears the actor state (AI.md 39)" },
		{ "objectreference.reset", Word::kShown, "not read: taken for a Revert, which writes the life state" },
		// held where the engine does it
		{ "actor.startcombat", Word::kGuarded, "refused at its entry in life state 6 (AI.md 26)" },
		{ "actor.stopcombat", Word::kGuarded, "PuppetStopRefused" },
		{ "actor.stopcombatalarm", Word::kGuarded, "PuppetStopRefused" },
		{ "actor.evaluatepackage", Word::kGuarded, "PuppetNoEvaluate" },
		{ "actor.movetopackagelocation", Word::kGuarded, "its pick: PuppetNoPick" },
		{ "actor.pathtoreference", Word::kGuarded, "its package: PuppetSlotsHeld; no speed in life state 6" },
		{ "actor.keepoffsetfromactor", Word::kGuarded, "no speed in life state 6" },
		{ "actor.setalert", Word::kGuarded, "read by the process update: PuppetNoProcess" },
		{ "actor.setlookat", Word::kGuarded, "PuppetLookServer" },
		{ "actor.setattackactoronsight", Word::kGuarded, "a fight's start: life state 6" },
		{ "actor.sendassaultalarm", Word::kGuarded, "a fight's start: life state 6" },
		{ "actor.sendtrespassalarm", Word::kGuarded, "BlockTrespassAlarm" },
		{ "actor.docombatspellapply", Word::kGuarded, "a cast of its own: no process update" },
		{ "actor.startcannibal", Word::kGuarded, "its package: PuppetSlotsHeld" },
		{ "actor.startvampirefeed", Word::kGuarded, "its package: PuppetSlotsHeld" },
		{ "objectreference.pushactoraway", Word::kGuarded, "the knock-down's gate refuses life state 6 (AI.md 26)" },
		{ "objectreference.knockareaeffect", Word::kGuarded, "the knock-down's gate refuses life state 6 (AI.md 26)" },
		{ "objectreference.forceaddragdolltoworld", Word::kGuarded, "the knock-down's gate refuses life state 6 (AI.md 26)" },
		{ "objectreference.enable", Word::kGuarded, "a new process: PuppetHeldFirstFrames" },
		{ "objectreference.enablenowait", Word::kGuarded, "a new process: PuppetHeldFirstFrames" },
		// no part of the hold
		{ "actor.addperk", Word::kPlain, "" }, { "actor.addshout", Word::kPlain, "" }, { "actor.addspell", Word::kPlain, "" },
		{ "actor.addtofaction", Word::kPlain, "" }, { "actor.allowbleedoutdialogue", Word::kPlain, "" }, { "actor.allowpcdialogue", Word::kPlain, "" },
		{ "actor.attachashpile", Word::kPlain, "" }, { "actor.cleararrested", Word::kPlain, "" }, { "actor.clearexpressionoverride", Word::kPlain, "" },
		{ "actor.clearkeepoffsetfromactor", Word::kPlain, "" }, { "actor.clearlookat", Word::kPlain, "" }, { "actor.damageactorvalue", Word::kPlain, "" },
		{ "actor.damageav", Word::kPlain, "" }, { "actor.dispelallspells", Word::kPlain, "" }, { "actor.dispelspell", Word::kPlain, "" },
		{ "actor.drawweapon", Word::kPlain, "" }, { "actor.enddeferredkill", Word::kPlain, "" }, { "actor.equipitem", Word::kPlain, "" },
		{ "actor.equipshout", Word::kPlain, "" }, { "actor.equipspell", Word::kPlain, "" }, { "actor.forceactorvalue", Word::kPlain, "" },
		{ "actor.forceav", Word::kPlain, "" }, { "actor.kill", Word::kPlain, "a death: the server's" }, { "actor.killessential", Word::kPlain, "a death: the server's" },
		{ "actor.killsilent", Word::kPlain, "a death: the server's" }, { "actor.modactorvalue", Word::kPlain, "" }, { "actor.modav", Word::kPlain, "" },
		{ "actor.modfactionrank", Word::kPlain, "" }, { "actor.modfavorpoints", Word::kPlain, "" }, { "actor.movetowhenunloaded", Word::kPlain, "" },
		{ "actor.openinventory", Word::kPlain, "" }, { "actor.playidle", Word::kPlain, "" }, { "actor.playidlewithtarget", Word::kPlain, "" },
		{ "actor.playsubgraphanimation", Word::kPlain, "" }, { "actor.removefromallfactions", Word::kPlain, "" }, { "actor.removefromfaction", Word::kPlain, "" },
		{ "actor.removeperk", Word::kPlain, "" }, { "actor.removeshout", Word::kPlain, "" }, { "actor.removespell", Word::kPlain, "" },
		{ "actor.resethealthandlimbs", Word::kPlain, "" }, { "actor.restoreactorvalue", Word::kPlain, "" }, { "actor.restoreav", Word::kPlain, "" },
		{ "actor.setactorvalue", Word::kPlain, "" }, { "actor.setallowflying", Word::kPlain, "" }, { "actor.setallowflyingex", Word::kPlain, "" },
		{ "actor.setalpha", Word::kPlain, "" }, { "actor.setav", Word::kPlain, "" }, { "actor.setbribed", Word::kPlain, "" },
		{ "actor.setcrimefaction", Word::kPlain, "" }, { "actor.setcriticalstage", Word::kPlain, "" }, { "actor.setdoingfavor", Word::kPlain, "" },
		{ "actor.setdontmove", Word::kPlain, "not the restraint's flag; the client holds nobody with it" }, { "actor.setexpressionoverride", Word::kPlain, "" },
		{ "actor.setfactionrank", Word::kPlain, "" }, { "actor.setforcedlandingmarker", Word::kPlain, "" }, { "actor.setghost", Word::kPlain, "" },
		{ "actor.setheadtracking", Word::kPlain, "" }, { "actor.setintimidated", Word::kPlain, "" }, { "actor.setnobleedoutrecovery", Word::kPlain, "" },
		{ "actor.setnotshowonstealthmeter", Word::kPlain, "" }, { "actor.setoutfit", Word::kPlain, "" }, { "actor.setplayerresistingarrest", Word::kPlain, "" },
		{ "actor.setplayerteammate", Word::kPlain, "" }, { "actor.setrelationshiprank", Word::kPlain, "" }, { "actor.setsubgraphfloatvariable", Word::kPlain, "" },
		{ "actor.setvehicle", Word::kPlain, "" }, { "actor.setvoicerecoverytime", Word::kPlain, "" }, { "actor.showbartermenu", Word::kPlain, "" },
		{ "actor.showgiftmenu", Word::kPlain, "" }, { "actor.startdeferredkill", Word::kPlain, "" }, { "actor.startsneaking", Word::kPlain, "" },
		{ "actor.unequipall", Word::kPlain, "" }, { "actor.unequipitem", Word::kPlain, "" }, { "actor.unequipshout", Word::kPlain, "" },
		{ "actor.unequipspell", Word::kPlain, "" }, { "actor.unlockowneddoorsincell", Word::kPlain, "" },
		{ "form.registerforanimationevent", Word::kPlain, "" }, { "form.registerforsleep", Word::kPlain, "" }, { "form.registerfortrackedstatsevent", Word::kPlain, "" },
		{ "form.unregisterforanimationevent", Word::kPlain, "" }, { "form.unregisterforsleep", Word::kPlain, "" },
		{ "form.unregisterfortrackedstatsevent", Word::kPlain, "" },
		{ "objectreference.activate", Word::kPlain, "" }, { "objectreference.addinventoryeventfilter", Word::kPlain, "" }, { "objectreference.additem", Word::kPlain, "" },
		{ "objectreference.addtomap", Word::kPlain, "" }, { "objectreference.applyhavokimpulse", Word::kPlain, "" }, { "objectreference.blockactivation", Word::kPlain, "" },
		{ "objectreference.cleardestruction", Word::kPlain, "" }, { "objectreference.createdetectionevent", Word::kPlain, "" },
		{ "objectreference.damageobject", Word::kPlain, "" }, { "objectreference.delete", Word::kPlain, "" }, { "objectreference.disable", Word::kPlain, "" },
		{ "objectreference.disablenowait", Word::kPlain, "" }, { "objectreference.ignorefriendlyhits", Word::kPlain, "" },
		{ "objectreference.interruptcast", Word::kPlain, "" }, { "objectreference.lock", Word::kPlain, "" },
		{ "objectreference.moveto", Word::kPlain, "writes no life state (AI.md 39's writers)" },
		{ "objectreference.movetomyeditorlocation", Word::kPlain, "as MoveTo" }, { "objectreference.movetonode", Word::kPlain, "as MoveTo" },
		{ "objectreference.placeactoratme", Word::kPlain, "" }, { "objectreference.placeatme", Word::kPlain, "" },
		{ "objectreference.playanimation", Word::kPlain, "" }, { "objectreference.playanimationandwait", Word::kPlain, "" },
		{ "objectreference.playgamebryoanimation", Word::kPlain, "" }, { "objectreference.removeallinventoryeventfilters", Word::kPlain, "" },
		{ "objectreference.removeallitems", Word::kPlain, "" }, { "objectreference.removeitem", Word::kPlain, "" }, { "objectreference.say", Word::kPlain, "" },
		{ "objectreference.setactorcause", Word::kPlain, "" }, { "objectreference.setactorowner", Word::kPlain, "" }, { "objectreference.setangle", Word::kPlain, "" },
		{ "objectreference.setanimationvariablebool", Word::kPlain, "" }, { "objectreference.setanimationvariablefloat", Word::kPlain, "" },
		{ "objectreference.setanimationvariableint", Word::kPlain, "" }, { "objectreference.setdestroyed", Word::kPlain, "" },
		{ "objectreference.setfactionowner", Word::kPlain, "" }, { "objectreference.setlocklevel", Word::kPlain, "" }, { "objectreference.setmotiontype", Word::kPlain, "" },
		{ "objectreference.setnofavorallowed", Word::kPlain, "" }, { "objectreference.setopen", Word::kPlain, "" }, { "objectreference.setposition", Word::kPlain, "" },
		{ "objectreference.setscale", Word::kPlain, "" }, { "objectreference.stoptranslation", Word::kPlain, "" }, { "objectreference.tethertohorse", Word::kPlain, "" },
		{ "objectreference.translateto", Word::kPlain, "" },
	};
	// The words that still reach the engine and touch the hold (kShown, kAiBit). May only shrink (client/test/hold_words_test.cpp).
	inline constexpr std::size_t kStillTouch = 4;

	constexpr bool Same(std::string_view a_any, std::string_view a_lower)
	{
		if (a_any.size() != a_lower.size()) {
			return false;
		}
		for (std::size_t k = 0; k < a_any.size(); ++k) {
			const char c = a_any[k];
			if ((c >= 'A' && c <= 'Z' ? static_cast<char>(c - 'A' + 'a') : c) != a_lower[k]) {
				return false;
			}
		}
		return true;
	}

	constexpr Word Classify(std::string_view a_native)
	{
		for (const auto& e : kWords) {
			if (Same(a_native, e.name)) {
				return e.word;
			}
		}
		return Word::kUnlisted;
	}

	// Whose the character is. a_server: the server streams or drives it; a_noLocalAi: in a session nobody it has not named is this game's either
	// (PuppetRules.h HoldsUnspoken). Never our player, another player's body, or a dead one.
	struct Who
	{
		bool session{}, player{}, body{}, dead{}, server{}, noLocalAi{};
	};
	constexpr bool Held(const Who& a_w) { return a_w.session && !a_w.player && !a_w.body && !a_w.dead && (a_w.server || a_w.noLocalAi); }

	enum class Do : std::uint8_t
	{
		kRun,      // the engine call, as before
		kRunHeld,  // the engine call, the mind guards holding from before it until a pass has restrained the character again
		kNote,     // no engine call: noted, the server's fact
		kRefuse    // no engine call, and said loudly: not classified
	};
	//   a_held: Held. a_corpse: a dead one the server runs (Held but for the death): a Resurrect stands it up into the hold.
	//   a_aiOffByUs: HoldAi has its AI off here; a_on: the word's first argument (EnableAI's, true when none).
	constexpr Do Decide(bool a_gate, bool a_held, bool a_corpse, std::string_view a_native, bool a_aiOffByUs, bool a_on)
	{
		if (!a_gate || (!a_held && !a_corpse)) {
			return Do::kRun;
		}
		const Word w = Classify(a_native);
		if (w == Word::kShown) {
			return Do::kRunHeld;
		}
		if (w == Word::kServers) {
			return Do::kNote;  // (a corpse too: the engine's SetRestrained stands it up alive, PuppetRules.h RestrainKeepsLife)
		}
		if (!a_held) {
			return Do::kRun;
		}
		if (w == Word::kAiBit) {
			return a_on && a_aiOffByUs ? Do::kNote : Do::kRun;  // (HoldAi switches it on when the character is shown here again)
		}
		return w == Word::kUnlisted ? Do::kRefuse : Do::kRun;
	}
}
