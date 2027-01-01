#pragma once

// Loadouts: the "best for this weapon" rules (docs/design/loadouts.md section 5). Engine-free on purpose: plain numbers in, a plain
// answer out, so tools/test/test_loadout_rules.py compiles and runs it with any C++20 compiler (no game, no CommonLib).
//
// What a suggestion is for: when a loadout's weapons change, offer the armour (from what the player OWNS) that suits the new weapons,
// scored with the game's own numbers (docs/re/COMBAT.md):
//   - armour: damage reduction % = min(fMaxArmorRating 80, rating x fArmorScalingFactor 0.12 + 3 per head/body/hands/feet piece worn);
//   - sneaking: the sound term of detection is (0.5 x worn armour weight + 12) x ..., so each point of armour weight is noise;
//   - the armour-skill perks multiply the rating: Juggernaut / Agile Defender (+20% a rank), Well Fitted / Custom Fit (+25% when
//     head, body, hands and feet are all that kind), Matching Set (+25% for a matching set). The multipliers are filled in by the
//     game side from the perks the player HAS (Perks below); the defaults are the vanilla values and are to be checked against the
//     perk export (tools/re/combat_export.py, perk entries) on the game PC: see Gaps in the design doc.
// It never acts: the result is a suggestion the player confirms (Loadouts.cpp shows it, applies it only on a yes).
//
// The grudge system (docs/design/coop-balance.md, in progress) tells the game which counters a squad has by tags; CounterHint maps
// those tags to the style that beats them and picks the player's saved loadout that is nearest to it. The vocabulary is below.

#include <algorithm>
#include <cstdint>
#include <string>
#include <vector>

namespace shieldkin::loadout_rules
{
	enum class Weapon : std::uint8_t
	{
		kNone,
		kSword,
		kDagger,
		kAxe,
		kMace,
		kGreatsword,
		kBattleaxe,  // two-handed axe or hammer
		kBow,
		kCrossbow,
		kStaff,
		kSpell,
		kShield,
		kTorch
	};

	enum class Style : std::uint8_t
	{
		kUnarmed,
		kOneHandShield,
		kDualWield,
		kTwoHanded,
		kArcher,
		kMage,
		kBattlemage,  // a one-hand weapon with a spell in the other hand
		kStealth      // a dagger or a bow played from the shadows (the loadout is marked stealth)
	};

	inline const char* Name(Style s)
	{
		constexpr const char* n[]{ "unarmed", "one-hand and shield", "dual wield", "two-handed", "archery", "magic", "battlemage", "stealth" };
		return n[static_cast<int>(s)];
	}

	inline bool OneHand(Weapon w) { return w == Weapon::kSword || w == Weapon::kDagger || w == Weapon::kAxe || w == Weapon::kMace; }
	inline bool TwoHand(Weapon w) { return w == Weapon::kGreatsword || w == Weapon::kBattleaxe; }
	inline bool Ranged(Weapon w) { return w == Weapon::kBow || w == Weapon::kCrossbow; }
	inline bool Magic(Weapon w) { return w == Weapon::kSpell || w == Weapon::kStaff; }

	// What the hands hold decides the style. `stealth` is the player's mark on the loadout ("I play this one from the shadows").
	inline Style StyleOf(Weapon right, Weapon left, bool stealth)
	{
		if (Ranged(right) || Ranged(left)) {
			return stealth ? Style::kStealth : Style::kArcher;
		}
		if (TwoHand(right) || TwoHand(left)) {
			return Style::kTwoHanded;
		}
		if (OneHand(right) && left == Weapon::kShield) {
			return Style::kOneHandShield;
		}
		if (OneHand(right) && OneHand(left)) {
			return stealth && right == Weapon::kDagger ? Style::kStealth : Style::kDualWield;
		}
		if ((OneHand(right) && Magic(left)) || (Magic(right) && OneHand(left))) {
			return Style::kBattlemage;
		}
		if (Magic(right) || Magic(left)) {
			return Style::kMage;
		}
		if (OneHand(right) || OneHand(left)) {
			return stealth && (right == Weapon::kDagger || left == Weapon::kDagger) ? Style::kStealth : Style::kOneHandShield;  // one weapon, a free hand: it guards like the shield style
		}
		return Style::kUnarmed;
	}

	enum class Kind : std::uint8_t { kLight, kHeavy, kCloth };

	// Enchantment tags a piece carries, matched against what the style wants.
	enum Tag : std::uint32_t
	{
		kTagNone = 0,
		kTagOneHanded = 1u << 0,
		kTagTwoHanded = 1u << 1,
		kTagMarksman = 1u << 2,
		kTagBlock = 1u << 3,
		kTagSneak = 1u << 4,
		kTagMagicka = 1u << 5,       // fortify magicka, magicka regeneration
		kTagSchoolCost = 1u << 6,    // cheaper spells of a school (the engine side only sets it for the school the loadout casts)
		kTagResist = 1u << 7,        // fortify health / resist (any damage)
		kTagStamina = 1u << 8,
	};

	// Armour slots that count for pieces and set bonuses: bit 0 head, 1 body, 2 hands, 3 feet; the rest (amulet, ring, circlet, cloak) are enchant carriers.
	enum Slot : std::uint32_t { kHead = 1, kBody = 2, kHands = 4, kFeet = 8, kJewel = 16 };

	struct Piece
	{
		std::uint32_t form{};
		std::uint32_t slot{};  // one Slot bit
		Kind          kind{ Kind::kCloth };
		float         rating{};  // the armour rating as the game shows it (smithing included)
		float         weight{};
		std::uint32_t tags{};
		std::uint32_t set{};  // pieces of one matching set share a non-zero number (the engine side uses the armour's keyword-less "set" as the model family)
	};

	struct Perks
	{
		float heavyRank{ 0 };            // Juggernaut ranks owned (0..5), +20% rating each
		float lightRank{ 0 };            // Agile Defender ranks owned (0..5), +20% rating each
		float fullSetBonus{ 0 };         // 0.25 when Well Fitted (heavy) / Custom Fit (light) is owned
		float matchingSetBonus{ 0 };     // 0.25 when Matching Set is owned
	};

	struct Weights
	{
		float defence;   // per point of damage reduction %
		float noise;     // per point of worn armour weight (the sneaking sound term's 0.5 x weight)
		float enchant;   // per wanted enchantment tag on a piece, in reduction-% equivalents
		std::uint32_t wanted;  // the tags this style wants
	};

	inline Weights WeightsOf(Style s)
	{
		switch (s) {
		case Style::kOneHandShield:
			return { 1.0f, 0.0f, 3.0f, kTagOneHanded | kTagBlock | kTagStamina | kTagResist };
		case Style::kDualWield:
			return { 0.9f, 0.02f, 3.0f, kTagOneHanded | kTagStamina | kTagResist };
		case Style::kTwoHanded:
			return { 1.0f, 0.0f, 3.0f, kTagTwoHanded | kTagStamina | kTagResist };
		case Style::kArcher:
			return { 0.5f, 0.30f, 3.0f, kTagMarksman | kTagStamina | kTagSneak };
		case Style::kStealth:
			return { 0.3f, 0.60f, 4.0f, kTagSneak | kTagMarksman | kTagOneHanded };
		case Style::kMage:
			return { 0.25f, 0.10f, 6.0f, kTagMagicka | kTagSchoolCost };
		case Style::kBattlemage:
			return { 0.6f, 0.05f, 4.0f, kTagMagicka | kTagSchoolCost | kTagOneHanded | kTagBlock };
		default:
			return { 0.8f, 0.0f, 2.0f, kTagResist };
		}
	}

	inline int Count(std::uint32_t v)
	{
		int n = 0;
		for (; v; v &= v - 1) {
			++n;
		}
		return n;
	}

	struct Stats
	{
		float reduction{};  // damage reduction %, as the engine computes it
		float weight{};
		int   pieces{};
		float magic{};      // enchant points that suit the style
		float score{};
	};

	// The set's numbers and its score for a style. `worn` holds one piece per slot at most (two in the same slot are not worn together).
	inline Stats Score(const std::vector<Piece>& worn, Style style, const Perks& perk)
	{
		const auto w = WeightsOf(style);
		Stats      s;
		float      rating = 0;
		int        heavy = 0, light = 0, headBodyHandsFeet = 0;
		std::uint32_t set = 0;
		bool       sameSet = true;
		for (const auto& p : worn) {
			rating += p.rating;
			s.weight += p.weight;
			if (p.slot & (kHead | kBody | kHands | kFeet)) {
				++s.pieces;
				++headBodyHandsFeet;
				heavy += p.kind == Kind::kHeavy;
				light += p.kind == Kind::kLight;
				if (p.set == 0 || (set != 0 && p.set != set)) {
					sameSet = false;
				}
				set = set ? set : p.set;
			}
			s.magic += static_cast<float>(Count(p.tags & w.wanted)) * w.enchant;
		}
		// the armour-skill perks multiply the rating of the pieces of their kind
		float mult = 1.0f;
		if (heavy > light) {
			mult += perk.heavyRank * 0.2f;
		} else if (light > heavy) {
			mult += perk.lightRank * 0.2f;
		}
		if (headBodyHandsFeet == 4 && (heavy == 4 || light == 4)) {
			mult += perk.fullSetBonus;
		}
		if (headBodyHandsFeet >= 2 && sameSet && set != 0) {
			mult += perk.matchingSetBonus;
		}
		s.reduction = (std::min)(80.0f, rating * mult * 0.12f + 3.0f * static_cast<float>(s.pieces));
		s.score = w.defence * s.reduction - w.noise * 0.5f * s.weight + s.magic;
		return s;
	}

	struct Reason
	{
		std::string text;
	};

	struct Suggestion
	{
		std::vector<std::uint32_t> armour;  // the forms to wear (empty: nothing better than what is worn)
		Stats                      now, better;
		std::vector<Reason>        reasons;
		bool                       worthIt{ false };
	};

	// The best armour from `owned` for the style, beside what the loadout wears now. A suggestion is only made when the gain is clear
	// (kMinGain score points): a small gain is not worth interrupting a player for.
	constexpr float kMinGain = 2.5f;

	inline Suggestion Suggest(const std::vector<Piece>& owned, const std::vector<std::uint32_t>& wearing, Style style, const Perks& perk)
	{
		Suggestion out;
		std::vector<Piece> cur;
		for (auto f : wearing) {
			for (const auto& p : owned) {
				if (p.form == f) {
					cur.push_back(p);
				}
			}
		}
		out.now = Score(cur, style, perk);

		// For each kind the player may commit to, the best piece per slot of that kind (cloth may fill any slot a kind has no piece for),
		// then the best set over the kinds. The jewellery is chosen after, one amulet / ring / circlet each, by what suits the style.
		std::vector<Piece> best;
		Stats              bestStats;
		bool               have = false;
		const auto         w = WeightsOf(style);
		for (Kind kind : { Kind::kHeavy, Kind::kLight, Kind::kCloth }) {
			std::vector<Piece> set;
			for (std::uint32_t slot : { kHead, kBody, kHands, kFeet }) {
				const Piece* pick = nullptr;
				float        pickScore = -1e9f;
				bool         ofKind = false;
				for (const auto& p : owned) {
					ofKind |= p.slot == slot && p.kind == kind;
				}
				for (const auto& p : owned) {  // (cloth fills a slot only when the kind has nothing for it)
					if (p.slot != slot || (ofKind ? p.kind != kind : (kind == Kind::kCloth || p.kind != Kind::kCloth))) {
						continue;
					}
					std::vector<Piece> one{ p };
					const float        sc = Score(one, style, perk).score;
					if (sc > pickScore) {
						pickScore = sc, pick = &p;
					}
				}
				if (pick) {
					set.push_back(*pick);
				}
			}
			// jewellery: each distinct jewel slot is not modelled by bits here; every owned jewel piece that carries a wanted tag is added, at most three
			std::vector<const Piece*> jewels;
			for (const auto& p : owned) {
				if (p.slot == kJewel && (p.tags & w.wanted)) {
					jewels.push_back(&p);
				}
			}
			std::sort(jewels.begin(), jewels.end(), [&](const Piece* a, const Piece* b) { return Count(a->tags & w.wanted) > Count(b->tags & w.wanted); });
			for (std::size_t i = 0; i < jewels.size() && i < 3; ++i) {
				set.push_back(*jewels[i]);
			}
			if (set.empty()) {
				continue;
			}
			const auto st = Score(set, style, perk);
			if (!have || st.score > bestStats.score) {
				best = set, bestStats = st, have = true;
			}
		}
		if (!have) {
			return out;
		}
		out.better = bestStats;
		out.worthIt = bestStats.score - out.now.score >= kMinGain;
		if (!out.worthIt) {
			return out;
		}
		for (const auto& p : best) {
			out.armour.push_back(p.form);
		}
		auto pct = [](float v) { return std::to_string(static_cast<int>(v + 0.5f)); };
		if (bestStats.reduction - out.now.reduction >= 1.0f) {
			out.reasons.push_back({ "blocks " + pct(bestStats.reduction) + "% of damage, up from " + pct(out.now.reduction) + "%" });
		}
		if (w.noise > 0.0f && bestStats.weight < out.now.weight - 1.0f) {
			out.reasons.push_back({ "lighter by " + pct(out.now.weight - bestStats.weight) + " (quieter when sneaking)" });
		}
		if (bestStats.magic > out.now.magic) {
			out.reasons.push_back({ "enchantments that suit " + std::string(Name(style)) });
		}
		return out;
	}

	// The perks that help a style, by their names in the game (shown with "you have it" / "not yet" by the game side).
	inline std::vector<std::string> PerksFor(Style s, Kind armour)
	{
		std::vector<std::string> v;
		switch (s) {
		case Style::kOneHandShield: v = { "Armsman", "Shield Wall", "Deflect Arrows", "Quick Reflexes" }; break;
		case Style::kDualWield: v = { "Dual Flurry", "Dual Savagery", "Armsman" }; break;
		case Style::kTwoHanded: v = { "Barbarian", "Champion's Stance", "Devastating Blow" }; break;
		case Style::kArcher: v = { "Overdraw", "Eagle Eye", "Steady Hand", "Quick Shot" }; break;
		case Style::kStealth: v = { "Stealth", "Muffled Movement", "Backstab", "Deadly Aim" }; break;
		case Style::kMage: v = { "Augmented Flames", "Augmented Frost", "Augmented Shock", "Mage Armor" }; break;
		case Style::kBattlemage: v = { "Armsman", "Mage Armor", "Quick Reflexes" }; break;
		default: break;
		}
		if (armour == Kind::kHeavy) {
			v.insert(v.end(), { "Juggernaut", "Well Fitted", "Matching Set" });
		} else if (armour == Kind::kLight) {
			v.insert(v.end(), { "Agile Defender", "Custom Fit", "Matching Set", "Unhindered" });
		}
		return v;
	}

	// ---- counter hints ------------------------------------------------------------------------------------------------------
	// The grudge system sends the tags of what a squad is built to counter / carries. Vocabulary (comma-separated):
	//   mage-hunter   resists or punishes spells        -> steel: a weapon style (one-hand and shield, two-handed)
	//   archers       volleys from range                -> shield and heavy armour (or close the distance)
	//   heavy         armoured melee                    -> two-handed or magic (armour-piercing, ignores armour)
	//   melee-rush    a charge into your face           -> one-hand and shield, or kite with a bow
	//   fire / frost / shock / poison   elemental damage -> an armour set with that resistance (reported as a note; the style is unchanged)
	//   stealth-killers   they come from the dark       -> heavy armour awake and a shield
	struct Hint
	{
		std::vector<Style> prefer;  // best first
		std::string        text;
	};

	inline Hint CounterHint(const std::string& tags)
	{
		Hint h;
		auto has = [&](const char* t) {
			const std::string s = "," + tags + ",";
			return s.find(std::string(",") + t + ",") != std::string::npos;
		};
		if (has("mage-hunter")) {
			h.prefer = { Style::kOneHandShield, Style::kTwoHanded, Style::kDualWield, Style::kArcher };
			h.text = "They have a mage-hunter: swap to steel and a sword";
		} else if (has("archers")) {
			h.prefer = { Style::kOneHandShield, Style::kBattlemage, Style::kTwoHanded };
			h.text = "They have archers: a shield and heavy armour";
		} else if (has("heavy")) {
			h.prefer = { Style::kTwoHanded, Style::kMage, Style::kBattlemage };
			h.text = "They are armoured: a two-handed weapon or magic";
		} else if (has("melee-rush")) {
			h.prefer = { Style::kOneHandShield, Style::kArcher };
			h.text = "They will rush you: a shield, or a bow and room";
		} else if (has("stealth-killers")) {
			h.prefer = { Style::kOneHandShield, Style::kTwoHanded };
			h.text = "They come from the dark: heavy armour and a shield";
		}
		for (const char* e : { "fire", "frost", "shock", "poison" }) {
			if (has(e)) {
				h.text += std::string(h.text.empty() ? "" : "; ") + "bring " + e + " resistance";
			}
		}
		return h;
	}

	// The saved loadout (by its style) nearest to the hint: the index into `styles`, or -1 when none suits (never the one already in use).
	inline int PickLoadout(const Hint& h, const std::vector<Style>& styles, int inUse)
	{
		for (auto want : h.prefer) {
			for (int i = 0; i < static_cast<int>(styles.size()); ++i) {
				if (i != inUse && styles[i] == want) {
					return i;
				}
			}
		}
		return -1;
	}
}
