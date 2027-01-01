#pragma once
// (r1098, 12-27; [Experimental] CorpsePlace) A dead placed character lies where the server says (`shieldkin.npc lies`, server-rs/src/corpses.rs).
// Engine-free: client/test/corpse_rules_test.cpp.
//
// The cause (stall-mq105-10-travel on d474c, 28 Dec): the server told a game that a placed character is dead, not where. A placed reference that is
// not persistent is in a game's memory only once its HOME cell has loaded there. Two wolves were led one and three cells from home and killed:
//  - the host came to where 0008222E lies and had no such reference: nothing there, for good;
//  - Bjorn's game had none of 000DC8DE for 18 s, then its home cell loaded and the death killed it there, 1,750 units from its body on the others' screens.
// So: one that is not in memory gets a body here, made of the server's NPC_ (Spawns.cpp, under the character's own id); when this game's own reference
// comes, that body goes and the reference is put where the server has it.

//
// (r1100, 12-28; [Experimental] LivingPlace) The LIVING one goes the same way (`shieldkin.npc stands`, `FORM:BASE`: who it is; where it is comes with the
// stream). r1048's evidence, 25 Dec 23:41: the host's engine had let the deer 000DC552 go while it fought beside the whole party; the server streamed it, the two
// others (341 and 1,473 units from the host) saw it, the host saw nothing for 45 s. A body is made of it here under its own id, the puppet path drives it as any
// other (Npcs.cpp: spawns::Body), and it goes when this game's own reference is on the screen: never two for longer than kBothUp.

#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <optional>
#include <string>

namespace shieldkin::corpse
{
	struct Lie
	{
		std::uint32_t form{}, space{}, base{};
		float         x{}, y{}, z{}, yaw{};
		bool          gone{};  // `FORM:-`: it lies nowhere any more
	};

	// One token: `FORM:SPACE:X:Y:Z:YAW:BASE` or `FORM:-`
	inline std::optional<Lie> Parse(const std::string& a_token)
	{
		unsigned f = 0, sp = 0, base = 0;
		Lie      l;
		if (std::sscanf(a_token.c_str(), "%x:%x:%f:%f:%f:%f:%x", &f, &sp, &l.x, &l.y, &l.z, &l.yaw, &base) == 7 && f && sp && base) {
			l.form = f, l.space = sp, l.base = base;
			return l;
		}
		char dash = 0;
		if (std::sscanf(a_token.c_str(), "%x:%c", &f, &dash) == 2 && dash == '-' && f && a_token.ends_with(":-")) {
			l = Lie{};
			l.form = f, l.gone = true;
			return l;
		}
		return std::nullopt;
	}

	// One token of `npc stands`: `FORM:BASE` or `FORM:-`
	struct Stand
	{
		std::uint32_t form{}, base{};  // base 0: no body of it any more
	};
	inline std::optional<Stand> ParseStand(const std::string& a_token)
	{
		unsigned f = 0, base = 0;
		int      end = 0;
		if (std::sscanf(a_token.c_str(), "%x:%x%n", &f, &base, &end) == 2 && f && base && static_cast<std::size_t>(end) == a_token.size()) {
			return Stand{ f, base };
		}
		const auto l = Parse(a_token);
		return l && l->gone ? std::optional(Stand{ l->form, 0 }) : std::nullopt;
	}

	inline constexpr double kAbsent = 1.0;      // a living one is missing this long, its place loaded, before a body is made: its cell's references may be coming in
	inline constexpr double kPlaceFresh = 5.0;  // older than this, the stream says nothing of where it is
	inline constexpr double kBothUp = 2.0;      // its own reference on the screen this long, wherever: the made body goes
	inline constexpr float  kOff = 1024.0f;     // level distance: a body each engine drops and slides lies within it; farther is another place
	inline constexpr double kMoveAgain = 5.0;   // seconds between two moves of one body
	inline constexpr int    kMoves = 5;         // a body that will not stay is left, and said

	struct Here
	{
		bool   placeLoaded{};   // the cell of the server's place is attached here, in our space
		bool   standIn{};       // it has a body here that we asked for
		bool   inMemory{};      // this game has the reference itself; the rest is of that reference
		bool   disabled{};
		bool   dead{};          // dead here (until then the death relay is asked for it)
		bool   shown{};         // its 3D is up
		bool   cellAttached{};  // the cell it is in is attached here
		bool   inPlaceCell{};   // that cell is the place's
		float  off{};           // level distance from the server's place; another space: huge
		double sinceMove{ 1e9 };
		int    moves{};
		// (r1100)
		bool   living{};        // the server has it alive: the place is the stream's, and the puppet path moves the reference once it is shown
		double absent{};        // how long it has been in no memory here with its place loaded
		double shownFor{};      // how long the reference itself has been on the screen
		bool   persistent{};    // a persistent one is always in memory: Npcs.cpp PlaceUnloaded moves it
	};

	enum class Act
	{
		kNone,
		kBody,    // make a body of it here
		kUnbody,  // take that body away: the reference itself lies there now
		kMove,    // put the reference at the server's place
	};

	constexpr Act DecideLiving(const Here& a_h)
	{
		if (!a_h.inMemory) {
			return a_h.placeLoaded && !a_h.standIn && a_h.absent >= kAbsent ? Act::kBody : Act::kNone;
		}
		const bool up = a_h.shown && !a_h.disabled;
		if (a_h.standIn && (!a_h.placeLoaded || (up && (a_h.off <= kOff || a_h.shownFor >= kBothUp)))) {
			return Act::kUnbody;  // (its place is not up here: neither is on a screen, and the reference is the one to come back)
		}
		// In memory in a cell that is not up here, while it stands in one that is: brought there, still on no screen. One that is shown, or whose 3D is
		// coming, is never moved here: the stream drives it (Npcs.cpp). Nor one that is dead here: only a living one is put somewhere (d474m, 28 Dec: a
		// moved ragdoll was thrown 8,800 units).
		return a_h.placeLoaded && !a_h.persistent && !a_h.dead && !a_h.cellAttached && !a_h.shown && !a_h.inPlaceCell && a_h.moves < kMoves && a_h.sinceMove >= kMoveAgain ? Act::kMove : Act::kNone;
	}

	// (coordinator, 12-28; [Experimental] CorpseMoveShown, default 0) a_moveShown: a body that is ON THE SCREEN is moved too. Off by default since the
	// first game run (proof build d474m, stall-mq105-10-travel): each engine's ragdoll comes to rest by its own physics (a troll floated down a river
	// in two games and snagged in the third; bodies slid past kOff on slopes), the move did not hold (5 of 5 for every body tried), and one moved
	// ragdoll was thrown 8,800 units down a mountainside in all three games (wolf 0008222C). A body on the screen is left where its engine has it;
	// where ragdolls rest is a matter for the server's own word about bodies, not for a move.
	// (r1177, [Experimental] CorpseHold) a_toFar: a dead body on no screen goes to the server's place although that is not loaded here either, before a cell of
	// its old one comes up and shows it there (leg 06, batch-1230-1410: three script-killed soldiers lay where each game's own save had left them, 6,800 to
	// 10,700 units from the server's place).
	constexpr Act Decide(bool a_gate, const Here& a_h, bool a_moveShown = false, bool a_toFar = false)
	{
		if (!a_gate) {
			return Act::kNone;
		}
		if (a_h.living) {
			return DecideLiving(a_h);
		}
		if (!a_h.inMemory) {
			return a_h.placeLoaded && !a_h.standIn ? Act::kBody : Act::kNone;
		}
		if (a_h.standIn && a_h.shown && a_h.dead && a_h.off <= kOff) {
			return Act::kUnbody;  // (not before: the screen is never without the body in between)
		}
		if (!a_h.dead || a_h.moves >= kMoves || a_h.sinceMove < kMoveAgain) {
			return Act::kNone;
		}
		if (a_h.shown && !a_moveShown) {
			return Act::kNone;  // (CorpseMoveShown=0: never a body on the screen)
		}
		if (a_h.cellAttached) {
			// (no 3D yet: a load is on its way, never moved under it, docs/re/crash-cart-horse.md; or disabled, on no screen)
			return a_h.shown && !a_h.disabled && a_h.off > kOff ? Act::kMove : Act::kNone;
		}
		// on no screen: brought when its place comes up here, so that it is there and nowhere else (disabled too: a story's Enable that this game holds
		// runs once its cell is attached, and then shows it there)
		if (a_h.placeLoaded && !a_h.inPlaceCell) {
			return Act::kMove;
		}
		return a_toFar && !a_h.placeLoaded && !a_h.shown && a_h.off > kOff ? Act::kMove : Act::kNone;
	}

	// ---------------------------------------------------------------------------------------------------------------------------------------------
	// (r1177, 12-30; [Experimental] CorpseHold) A dead body ON THE SCREEN rests where the server says, within a bound.
	//
	// The cause: every game killed the same character at the same moment and then let its own engine's ragdoll fall, with nothing to agree on afterwards. Build
	// g12p, legs 00-06 on 30 Dec: of 67 bodies killed by a player's blow 30 lay more than 2 m apart between two screens 3 s later, 7 more than 7 m, the worst 35 m;
	// and 3 s was not the end of it: a troll in a river drifted on for 29 m (d474m). Moving the reference (CorpseMoveShown) does not move a ragdoll that is in the
	// world. So the ragdoll's rigid bodies are written, as BrawlBodies.cpp writes them for a server ragdoll: all of them by ONE offset, never a bone alone.
	//
	// What it does, in the order asked:
	//  - inside the bound: nothing. The fall, its pose and its heading are the engine's own.
	//  - outside it and still leaving: the outward part of the root's speed fades (kFade), the same amount taken off every body. It falls and rolls on. One
	//    carried slowly (a river) is held at the bound.
	//  - below the server's place (over an edge, through a floor), or farther than kGlide once it has slowed or has only just come up here: put back at the place.
	//  - outside the bound and slowed (or old): glides back inside at kGlideSpeed.
	// The last two are moves, and count: after `tries` of them it is left, and said as a FAIL.
	struct HoldCfg
	{
		float bound{ 50.0f };  // level units from the server's place the body's root may rest (0.7 m)
		float drop{ 110.0f };  // units below the server's place: it fell off something
		int   tries{ 5 };
	};
	inline constexpr float  kSlack = 10.0f;        // past the bound before it is moved (it is slowed at the bound)
	inline constexpr float  kInside = 0.6f;        // a glide ends this share of the bound from the place
	inline constexpr float  kFade = 30.0f;         // 1/s: a body leaving at 1,500 units a second goes some 50 past the bound
	inline constexpr float  kBack = 2.0f;          // 1/s: how fast one carried out is led back, per unit past the bound
	inline constexpr double kStayed = 10.0;        // seconds inside since its last move: its moves are counted anew
	inline constexpr float  kSlow = 60.0f;         // units a second: the root has slowed
	inline constexpr double kOld = 3.0;            // seconds: moved whatever its speed (a river carries it for ever)
	inline constexpr double kFresh = 0.5;          // seconds: its 3D has only just come up here
	inline constexpr float  kGlide = 210.0f;       // farther than this it is put back at once, not dragged across the floor
	inline constexpr float  kGlideSpeed = 300.0f;  // units a second
	inline constexpr float  kLift = 20.0f;         // the root of one that lies is about this high over its feet's place
	inline constexpr float  kReseatLift = 30.0f;
	inline constexpr float  kTooFar = 2048.0f;     // another place altogether: never moved across it
	inline constexpr double kBetween = 1.0;        // seconds between two moves

	struct HoldState
	{
		double since{ -1.0 };  // it lies on this screen since
		int    tries{};
		bool   gliding{};
		double movedAt{ -1e9 };
		bool   over{};         // left: too many moves, or too far
		int    said{};         // the rest lines said (3, 10, 30 s)
		float  worst{};        // the farthest level distance seen
	};

	enum class Hold
	{
		kNone,
		kSlow,    // take `dv` off every body's speed
		kGlide,   // move every body by `shift` (and take `dv` off)
		kReseat,  // move every body by `shift`, and stop them
		kFail,    // left from here (said once)
	};
	struct HoldStep
	{
		Hold  act{ Hold::kNone };
		float shift[3]{}, dv[3]{};
		float level{}, height{};  // before it: from the server's place; height: over it (+) or under it (-)
		bool  begins{};           // a new move (one log line)
	};

	// One frame. a_at, a_vel: the ragdoll's root body, game units; a_place: the server's; a_now, a_dt: seconds.
	inline HoldStep StepHold(const HoldCfg& a_c, HoldState& a_s, const float (&a_at)[3], const float (&a_vel)[3], const float (&a_place)[3], double a_now, float a_dt)
	{
		HoldStep    o;
		const float dx = a_at[0] - a_place[0], dy = a_at[1] - a_place[1];
		o.level = std::sqrt(dx * dx + dy * dy), o.height = a_at[2] - a_place[2];
		if (!std::isfinite(o.level) || !std::isfinite(o.height) || !std::isfinite(a_vel[0] + a_vel[1] + a_vel[2])) {
			return o;  // (never a number like that written back)
		}
		if (a_s.since < 0.0) {
			a_s.since = a_now;
		}
		a_s.worst = (std::max)(a_s.worst, o.level);
		const double age = a_now - a_s.since;
		const float  dt = (std::min)((std::max)(a_dt, 0.0f), 0.05f);
		const float  ux = o.level > 1.0f ? dx / o.level : 0.0f, uy = o.level > 1.0f ? dy / o.level : 0.0f;
		if (o.level > a_c.bound) {
			if (const float out = a_vel[0] * ux + a_vel[1] * uy; out > 1.0f) {
				// (one carried slowly, a river's: all of it, and a little back, so that it stays at the bound without a move)
				const float take = out < kSlow ? out + (std::min)(kBack * (o.level - a_c.bound), kSlow) : out * (1.0f - std::exp(-kFade * dt));
				o.dv[0] = -ux * take, o.dv[1] = -uy * take;
				o.act = Hold::kSlow;
			}
		}
		if (a_s.over) {
			return o;
		}
		const bool fell = o.height < -a_c.drop;
		const bool out = o.level > a_c.bound + kSlack;
		if (a_s.gliding) {
			// ends inside the bound; or gives up this one (something is in the way), and the next is another try
			a_s.gliding = !fell && o.level > a_c.bound * kInside + 2.0f && a_now - a_s.movedAt < kBetween;
		}
		if (!a_s.gliding) {
			if (!fell && !out) {
				if (a_s.tries > 0 && a_now - a_s.movedAt > kStayed) {
					a_s.tries = 0;
				}
				return o;
			}
			const float speed = std::sqrt(a_vel[0] * a_vel[0] + a_vel[1] * a_vel[1] + a_vel[2] * a_vel[2]);
			const bool  fresh = age < kFresh && o.level > kGlide;
			if ((!fell && !fresh && speed > kSlow && age < kOld) || a_now - a_s.movedAt < kBetween) {
				return o;  // (let it fall)
			}
			if (o.level > kTooFar || a_s.tries >= a_c.tries) {
				a_s.over = true;
				o.act = Hold::kFail;
				return o;
			}
			++a_s.tries, a_s.movedAt = a_now, o.begins = true;
			if (fell || o.level > kGlide) {
				o.act = Hold::kReseat;
				o.shift[0] = -dx, o.shift[1] = -dy, o.shift[2] = kReseatLift - o.height;
				o.dv[0] = o.dv[1] = 0.0f;
				return o;
			}
			a_s.gliding = true;
		}
		const float left = o.level - a_c.bound * kInside;
		const float step = (std::min)(left, kGlideSpeed * dt);
		const float share = left > 0.0f ? step / left : 1.0f;
		o.act = Hold::kGlide;
		o.shift[0] = -ux * step, o.shift[1] = -uy * step;
		o.shift[2] = (std::max)(0.0f, kLift - o.height) * share;  // (back up the slope it slid down; never pushed down)
		return o;
	}

	// The rest lines: at 3, 10 and 30 s on this screen. The seconds of the one that is due, or 0.
	inline int RestDue(HoldState& a_s, double a_now)
	{
		constexpr int kAt[3]{ 3, 10, 30 };
		if (a_s.since < 0.0 || a_s.said >= 3 || a_now - a_s.since < kAt[a_s.said]) {
			return 0;
		}
		return kAt[a_s.said++];
	}
}
