#pragma once
// (mq-run round 327, [Experimental] CommandBudget) When a queued engine command may be sent to the game's Papyrus VM. No engine types:
// client/test/command_budget_test.cpp runs it with any C++20 compiler (tools/test/test_command_budget.py).
//
// The fault (Helgen, rounds 320/323): Quests.cpp sent one command, waited for that call's stack callback (about a frame), then sent
// the next. The server's 986 commands around the players' release took 25-29 s in the guests' games, and the release sat at the back.
//
// The rule, three kinds of command:
//   kLock     a player lock (server-rs/src/playerlock.rs's list: a fact, the latest wins). It never enters the world queue: it is
//             sent the frame it arrives, whatever is queued or in flight there. Among themselves locks keep their arrival order PER
//             THING (the "key": the controls, the restraint, the ghost flag...): one call per thing in flight at a time, the next
//             only after its callback, so a lock and its release can never swap in the VM. A newer command for a single-switch
//             thing (everything but the controls) replaces an older one for the same thing that has not been sent yet: the older
//             one is dropped, never sent after the newer. The controls are flag sets (Disable of some, Enable of others), so those
//             are never dropped, only kept in order.
//   kInstant  a native on the list below, known not to wait in the VM. Sent without waiting for its callback, in queue order, up
//             to `budget` a frame. Two holds keep the order the script made: (1) not while an earlier call on the SAME target is
//             still in flight (the VM gives no order between two stacks; the callback does); (2) not while a slow one is in flight.
//   kSlow     everything else: one at a time as before. It is sent only when nothing of the world queue is in flight, and nothing
//             behind it is sent until its callback (or the 5 s watchdog).
// Nothing ever passes a command ahead of it in the world queue: the first one that must wait stops the frame.
//
// (r985, 12-23, [Experimental] CommandPerRef) That last sentence made one reference's call everyone's: Helgen Keep's cell set-up plays 'close' and
// waits for 'closing' on six portcullis poles lying far off (0002E300..0002E305); the native waits in the VM with no time limit for an event that
// comes only at the end of the reference's own clip, so each held the server's next words 5 s in every game: a gate shown 28.7 and 30.4 s late.
// Nothing waits for such a call's result: the server's script went on the moment it made it. With the switch a slow call on a thing of the world
// (any target but the player) is that thing's own (`Own`): sent without holding anybody else, and only the later commands of the SAME thing, or
// ones that name it in an argument (a MoveTo's marker), wait for its callback or the watchdog. What is left as it was: every slow call waits for the
// quick calls before it (about a frame), and one on the player or on nothing (a move, a fade) holds what comes after it. The player's and
// nobody's commands keep one order among themselves. One frame's walk is `Frame` below.
//
// (r1047, 12-25, [Experimental] EnableLastWins) A story that switches a group on and off again in one moment (nav-helgen-party-gate, build 467: two
// boxes of one held gate let go together, the first enables the markers 000D9606 and 000D9611 with their 126 children, the second disables them)
// left 256 calls in the queue. The ledger had 0 before and after, but the budget spread the calls over 0.3-0.5 s, so every screen showed 128
// things come and go. `DropSuperseded` below: an Enable that a later queued Disable of the same thing undoes is not sent. Never a Disable.
//
// Bound per frame: at most `budget` (32) world calls + one lock call per thing (12 things) sent to the VM.
#include <algorithm>
#include <cctype>
#include <cstddef>
#include <cstdint>
#include <optional>
#include <set>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace shieldkin::cmdq
{
	inline constexpr std::size_t   kBudget = 32;          // world calls sent a frame without waiting
	inline constexpr double        kWatchdog = 5.0;       // s: a call whose callback never comes is given up
	inline constexpr std::size_t   kBacklogLog = 100;     // a backlog above this is logged once, and once more when it drains
	inline constexpr std::uint32_t kPlayerRef = 0x14;

	enum class Kind { kLock, kInstant, kSlow };

	inline std::string Lower(std::string_view a)
	{
		std::string s(a);
		std::transform(s.begin(), s.end(), s.begin(), [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
		return s;
	}

	// The thing a player-lock command sets (0: not a lock). playerlock.rs `is_lock`: the actor setters on the player only, the Game
	// ones on no target or the player.
	inline int LockKey(std::string_view a_native, std::uint32_t a_target)
	{
		const std::string n = Lower(a_native);
		const bool        player = a_target == kPlayerRef;
		if (n == "game.disableplayercontrols" || n == "game.enableplayercontrols") {
			return player || a_target == 0 ? 1 : 0;
		}
		static constexpr std::string_view actor[] = { "actor.setrestrained", "actor.setdontmove", "actor.setghost", "actor.setunconscious" };
		static constexpr std::string_view game[] = { "game.setplayeraidriven", "game.sethudcartmode", "game.enablefasttravel", "game.setplayerreportcrime",
			"game.setinchargen" };
		for (std::size_t k = 0; k < std::size(actor); ++k) {
			if (n == actor[k]) {
				return player ? static_cast<int>(2 + k) : 0;
			}
		}
		for (std::size_t k = 0; k < std::size(game); ++k) {
			if (n == game[k]) {
				return player || a_target == 0 ? static_cast<int>(6 + k) : 0;
			}
		}
		return 0;
	}
	inline constexpr int kControlsKey = 1;  // flag sets: kept in order, never replaced
	inline constexpr int kLockKeys = 10;    // keys 1..10

	// Natives that return without waiting (by method name; the class only for the exclusions). The code had no notion of latent
	// before this round, so the list is ours and deliberately short: a native not named here stays one at a time.
	inline bool InstantMethod(std::string_view a_method)
	{
		static constexpr std::string_view k[] = {
			// references
			"enable", "disable", "enablenowait", "disablenowait", "setopen", "lock", "setlocklevel", "blockactivation", "setactorowner", "setfactionowner",
			"additem", "removeitem", "setdestroyed", "setmotiontype", "setanimationvariablebool", "setanimationvariableint", "setanimationvariablefloat",
			// actors
			"setrestrained", "setdontmove", "setghost", "setunconscious", "setalert", "evaluatepackage", "addtofaction", "removefromfaction", "setfactionrank",
			"setrelationshiprank", "setav", "setactorvalue", "modav", "modactorvalue", "forceav", "forceactorvalue", "damageav", "damageactorvalue", "restoreav",
			"restoreactorvalue", "setoutfit", "equipitem", "unequipitem", "unequipall", "addspell", "removespell", "addperk", "setnobleedoutrecovery",
			"allowbleedoutdialogue", "allowpcdialogue", "setplayerteammate", "stopcombat", "stopcombatalarm", "setcrimefaction", "setheadtracking", "setlookat",
			"clearlookat", "enableai", "setattackactoronsight", "ignorefriendlyhits", "setnotshowonstealthmeter", "setessential", "setprotected", "setinvulnerable",
			// quests, aliases, globals, factions
			"setobjectivedisplayed", "setobjectivecompleted", "setobjectivefailed", "setactive", "forcerefto", "forcerefifempty", "clear", "setvalue", "setvalueint",
			"mod", "setenemy", "setally", "setreaction", "setplayerenemy", "setcrimegold", "setcrimegoldviolent",
			// the rest
			"notification", "trace", "shakecamera", "shakecontroller", "forceactive", "add", "remove",
		};
		const std::string m = Lower(a_method);
		return std::find(std::begin(k), std::end(k), std::string_view(m)) != std::end(k);
	}

	// `a_fade`: the first argument is a true bool (Enable's abFadeIn, Disable's abFadeOut).
	inline Kind Classify(std::string_view a_native, std::uint32_t a_target, bool a_fade)
	{
		if (LockKey(a_native, a_target)) {
			return Kind::kLock;
		}
		const std::string n = Lower(a_native);
		const auto        dot = n.find('.');
		const std::string cls = dot == std::string::npos ? std::string() : n.substr(0, dot);
		const std::string method = dot == std::string::npos ? n : n.substr(dot + 1);
		if (cls == "shieldkin") {
			return Kind::kInstant;  // ours: applied in place, never sent to the VM
		}
		// slow by nature, whatever the list says: waits, moves, scenes, fades
		if (cls == "scene" || cls == "utility" || n.find("wait") != std::string::npos || n.find("moveto") != std::string::npos ||
			n.find("fade") != std::string::npos || n.find("translat") != std::string::npos) {
			return method == "enablenowait" || method == "disablenowait" ? Kind::kInstant : Kind::kSlow;
		}
		if ((method == "enable" || method == "disable") && a_fade) {
			return Kind::kSlow;
		}
		// a class whose add / remove / clear is not the instant one we mean stays slow
		if ((method == "add" || method == "remove") && cls != "musictype") {
			return Kind::kSlow;
		}
		if (method == "clear" && cls != "referencealias" && cls != "alias" && cls != "locationalias") {
			return Kind::kSlow;
		}
		if ((method == "enable" || method == "disable" || method == "lock") && cls != "objectreference" && cls != "actor") {
			return Kind::kSlow;
		}
		return InstantMethod(method) ? Kind::kInstant : Kind::kSlow;
	}

	// ---- the world queue ---------------------------------------------------------------------------------------------------------
	enum class Go { kStop, kWait, kNoWait };

	struct Flight
	{
		std::uint64_t id{ 0 };
		std::uint64_t key{ 0 };  // the target (0: none, e.g. a global native: those are held one behind the other too)
		bool          slow{ false };
		double        since{ 0.0 };
		bool          own{ false };  // (r985) a slow call that holds its own thing alone
	};

	// (r985) A slow call that holds only the later commands of its own thing.
	constexpr bool Own(Kind a_kind, std::uint32_t a_target) { return a_kind == Kind::kSlow && a_target != 0 && a_target != kPlayerRef; }

	class Lane
	{
	public:
		// The front command of the queue: send it now (and how), or stop the frame. `a_sent`: calls sent this frame already.
		// `a_on` false = the gate off: one in flight, each waited for.
		Go Decide(Kind a_kind, std::uint64_t a_key, std::size_t a_sent, bool a_on, std::size_t a_budget = kBudget) const
		{
			if (!a_on) {
				return flights_.empty() ? Go::kWait : Go::kStop;
			}
			if (a_kind != Kind::kInstant) {
				return flights_.empty() ? Go::kWait : Go::kStop;
			}
			if (a_sent >= a_budget) {
				return Go::kStop;
			}
			for (const auto& f : flights_) {
				if (f.slow || f.key == a_key) {
					return Go::kStop;
				}
			}
			return Go::kNoWait;
		}
		void Sent(std::uint64_t a_id, std::uint64_t a_key, bool a_slow, double a_now, bool a_own = false) { flights_.push_back({ a_id, a_key, a_slow, a_now, a_own }); }
		const std::vector<Flight>& Flights() const { return flights_; }
		// Its callback came (or it was never sent after all). False: not ours (given up by the watchdog already).
		bool Finished(std::uint64_t a_id)
		{
			const auto it = std::find_if(flights_.begin(), flights_.end(), [&](const Flight& f) { return f.id == a_id; });
			if (it == flights_.end()) {
				return false;
			}
			flights_.erase(it);
			return true;
		}
		// The watchdog: flights older than `a_after` are given up and returned.
		std::vector<Flight> Expire(double a_now, double a_after = kWatchdog)
		{
			std::vector<Flight> out;
			for (auto it = flights_.begin(); it != flights_.end();) {
				if (a_now - it->since > a_after) {
					out.push_back(*it);
					it = flights_.erase(it);
				} else {
					++it;
				}
			}
			return out;
		}
		bool        Has(std::uint64_t a_key) const { return std::any_of(flights_.begin(), flights_.end(), [&](const Flight& f) { return f.key == a_key; }); }
		std::size_t InFlight() const { return flights_.size(); }
		bool        Idle() const { return flights_.empty(); }

	private:
		std::vector<Flight> flights_;
	};

	// ---- (r985, CommandPerRef) one frame's walk over the world queue, oldest first ------------------------------------------------------
	class Frame
	{
	public:
		enum class Do
		{
			kSend,      // to the VM now
			kSendHold,  // to the VM now, and nothing after it until its callback (the player's or nobody's slow call)
			kSkip,      // stays queued: its thing's earlier call is not done; look at the next one
			kStop,      // stays queued, and so does all behind it
		};
		// `a_args`: the forms its arguments name. The caller sends on kSend / kSendHold (`Lane::Sent`, own = `Own`) before it asks again.
		Do Next(const Lane& a_lane, Kind a_kind, std::uint32_t a_target, const std::vector<std::uint32_t>& a_args, std::size_t a_sent, std::size_t a_budget = kBudget)
		{
			if (a_sent >= a_budget) {
				return Do::kStop;
			}
			const bool own = Own(a_kind, a_target);
			const auto names = [&](std::uint64_t a_key) {
				return a_key != 0 && (a_key == a_target || std::find(a_args.begin(), a_args.end(), static_cast<std::uint32_t>(a_key)) != a_args.end());
			};
			const bool ours = a_target == 0 || a_target == kPlayerRef;  // the player's and nobody's: one order among themselves
			// an older command of its thing is still queued
			bool behind = (ours && oursWait_) || std::any_of(waiting_.begin(), waiting_.end(), names);
			for (const auto& f : a_lane.Flights()) {
				if (f.own) {
					behind = behind || names(f.key);
				} else if (f.slow || f.key == a_target || names(f.key) || a_kind != Kind::kInstant) {
					return Do::kStop;  // a call that holds everybody, or a quick one about a frame from done: the order stays
				}
			}
			if (behind) {
				if (ours) {
					oursWait_ = true;
				}
				waiting_.push_back(a_target);
				return Do::kSkip;
			}
			return a_kind == Kind::kInstant || own ? Do::kSend : Do::kSendHold;
		}

	private:
		std::vector<std::uint64_t> waiting_;  // the things with a command left queued in this walk
		bool                       oursWait_{ false };
	};

	// ---- (r1047, EnableLastWins) an Enable that a queued Disable undoes is not sent --------------------------------------------------------
	// Enable / Disable and their NoWait forms: which way (nullopt: another native).
	inline std::optional<bool> EnableWord(std::string_view a_native)
	{
		const std::string n = Lower(a_native);
		if (n == "objectreference.enable" || n == "objectreference.enablenowait") {
			return true;
		}
		if (n == "objectreference.disable" || n == "objectreference.disablenowait") {
			return false;
		}
		return std::nullopt;
	}

	// What the rule reads of a queued command. `thing`: its target is known in this game and is not a character. Anything else (a character, an id
	// this game has nothing for) is left alone: its Enable does more than show it (its body, its AI), or we cannot tell what it is.
	struct Look
	{
		std::string_view           native;
		std::uint32_t              target{ 0 };
		bool                       fade{ false };
		bool                       thing{ false };
		std::vector<std::uint32_t> args;  // the forms its arguments name
	};

	// Takes out of the queue (oldest first) every Enable of a thing whose next Enable / Disable that is sent is a Disable, and returns how many. The
	// thing ends off either way; sending the Enable only flashed it. A Disable is never dropped: Disable then Enable is how a script makes the engine
	// build a thing again (a light after a move, a trap or a rack put back), and an Enable of what is already on does nothing. The Enable is kept
	// with a command between the two that touches the reference (its target or an argument), or any slow command between them (a move, a wait, an
	// animation: the script meant the thing to be there meanwhile). Nothing changes its order. One walk, newest first.
	template <class Queue, class LookAt>
	std::size_t DropSuperseded(Queue& a_queue, LookAt a_look)
	{
		std::set<std::uint32_t> off;   // things with a later Disable, and nothing since (walking back) that needs them on
		std::vector<bool>       drop(a_queue.size(), false);
		std::size_t             n = 0;
		for (std::size_t k = a_queue.size(); k-- > 0;) {
			const Look c = a_look(a_queue[k]);
			if (const auto word = EnableWord(c.native); word && c.target != 0) {
				if (!*word) {
					off.insert(c.target);
				} else if (c.thing && off.contains(c.target)) {
					drop[k] = true;
					++n;
				}
				continue;
			}
			if (Classify(c.native, c.target, c.fade) == Kind::kSlow) {
				off.clear();
				continue;
			}
			off.erase(c.target);
			for (const auto a : c.args) {
				off.erase(a);
			}
		}
		if (n) {
			Queue kept;
			for (std::size_t k = 0; k < a_queue.size(); ++k) {
				if (!drop[k]) {
					kept.push_back(std::move(a_queue[k]));
				}
			}
			a_queue = std::move(kept);
		}
		return n;
	}

	// ---- (r1095, StoryEnableStale) an Enable the server has taken back since is not sent ------------------------------------------------------
	// The server says a switched thing twice: its `enable` fact, put on at once (StatePipe.cpp ApplyWants), and the script's call, which waits here for
	// the VM. The fact of a call is always sent before the call, so what the server last told of the thing (`a_told`) is never older than a call
	// still queued: an Enable of a thing told off since is old news. Helgen Keep's racks, build 473: enabled as the cell loads, disabled as the
	// weapon lands, both told in one moment; the fact's 0 went on, then the queued Enables ran over it (4 s and more on the host's screen), the
	// Disables behind a slow call. DropSuperseded keeps such an Enable (the slow call stands between the two). Only an Enable: a Disable goes always.
	inline bool StaleEnable(bool a_on, std::string_view a_native, bool a_thing, std::optional<std::int32_t> a_told)
	{
		return a_on && a_thing && a_told && *a_told == 0 && EnableWord(a_native) == true;
	}

	// ---- (r1095, ScriptOpenLatent) a script's own SetOpen waits --------------------------------------------------------------------------------
	// Classify goes by the method's name: default2StateActivator.SetOpen read as the engine's quick ObjectReference.SetOpen. It is a script function
	// that waits for the reference's animation (up to the 5 s watchdog), and as a quick call "about a frame from done" it stopped every slow call,
	// and all behind it. With the switch it is a slow call of its own thing (`Own`).
	inline Kind WithScriptOpen(bool a_on, Kind a_kind, std::string_view a_native)
	{
		const std::string n = Lower(a_native);
		const auto        dot = n.find('.');
		return a_on && dot != std::string::npos && n.substr(dot + 1) == "setopen" && n.substr(0, dot) != "objectreference" ? Kind::kSlow : a_kind;
	}

	// ---- the lock lane -----------------------------------------------------------------------------------------------------------
	// Player locks waiting for their turn, oldest first. T is the command (the test's is an int).
	template <class T>
	class Locks
	{
	public:
		struct Item
		{
			int           key;
			std::uint64_t seq;  // arrival order
			T             cmd;
		};
		// A lock arrives. Returns how many older unsent ones it replaced (see the rule at the top).
		std::size_t Put(int a_key, T a_cmd)
		{
			std::size_t dropped = 0;
			if (a_key != kControlsKey) {
				dropped = static_cast<std::size_t>(std::erase_if(items_, [&](const Item& i) { return i.key == a_key; }));
			}
			items_.push_back({ a_key, ++seq_, std::move(a_cmd) });
			return dropped;
		}
		// The ones to send this frame, in arrival order: the oldest of each thing with none of that thing in flight. The caller
		// sends each and calls `a_lane.Sent` (key = the thing) for those the VM took.
		std::vector<Item> Take(const Lane& a_lane)
		{
			std::vector<Item> out;
			bool              taken[kLockKeys + 2] = {};
			for (auto it = items_.begin(); it != items_.end();) {
				const int k = it->key;
				if (k < 0 || k > kLockKeys || taken[k] || a_lane.Has(static_cast<std::uint64_t>(k))) {
					if (k >= 0 && k <= kLockKeys) {
						taken[k] = true;  // nothing newer of this thing passes it
					}
					++it;
					continue;
				}
				taken[k] = true;
				out.push_back(std::move(*it));
				it = items_.erase(it);
			}
			return out;
		}
		std::size_t Size() const { return items_.size(); }

	private:
		std::vector<Item> items_;
		std::uint64_t     seq_{ 0 };
	};

	// ---- the backlog's two log lines ---------------------------------------------------------------------------------------------
	struct Backlog
	{
		bool        over{ false };
		double      since{ 0.0 };
		std::size_t peak{ 0 };
		enum class Say { kNothing, kOver, kDrained };
		// Each frame, with what is still queued and whether anything is in flight.
		Say Note(std::size_t a_queued, bool a_idle, double a_now)
		{
			if (!over) {
				if (a_queued > kBacklogLog) {
					over = true, since = a_now, peak = a_queued;
					return Say::kOver;
				}
				return Say::kNothing;
			}
			peak = (std::max)(peak, a_queued);
			if (a_queued == 0 && a_idle) {
				over = false;
				return Say::kDrained;
			}
			return Say::kNothing;
		}
	};
}
