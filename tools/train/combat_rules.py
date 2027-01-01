#!/usr/bin/env python3
"""Skyrim's combat formulas as a pure-Python reference (docs/design/combat-training.md, piece A).

Every number the game keeps in its files comes from the export (tools/re/combat_export.py: GMSTs, records,
actor value rates); this module holds only the *shape* of the formulas. Where the engine uses a constant that is
not in the files, it sits in ENGINE_DEFAULTS with the source named, so nothing is silently hand-typed.

  rules = Rules.load("combat.json")        # or Rules(data_dict)
  rules.weapon_damage(7, skill=40)         # an iron sword at One-handed 40
  rules.armor_reduction([25, 15, 10, 10])  # four iron pieces

Sources for formula shapes (UESP, Skyrim namespace; numbers are checked against the export):
  Skyrim:Damage, Skyrim:Armor, Skyrim:Block, Skyrim:Archery, Skyrim:Leveling, Skyrim:Health (en.uesp.net).
NPC health/magicka/stamina/skills per level were fitted to and are checked against the game's own precomputed
DNAM values for every fixed-level auto-calc NPC (see verify_npc_stats; agreement is reported in COMBAT-DATA.md).

Provisional (not yet verified against the game, to be settled by the phase-F fixtures): the NPC skill damage
multiplier, the stagger threshold on the target (only the attacker's magnitude is modelled), bow draw timing.
"""
import json, math, random
from pathlib import Path

SKILLS = ["OneHanded", "TwoHanded", "Marksman", "Block", "Smithing", "HeavyArmor", "LightArmor", "Pickpocket",
          "Lockpicking", "Sneak", "Alchemy", "Speechcraft", "Alteration", "Conjuration", "Destruction", "Illusion",
          "Restoration", "Enchanting"]
SKILL_AV = {name: 6 + i for i, name in enumerate(SKILLS)}      # actor value indices 6..23
AV_HEALTH, AV_MAGICKA, AV_STAMINA = 24, 25, 26
AV_DAMAGE_RESIST, AV_POISON, AV_FIRE, AV_SHOCK, AV_FROST, AV_MAGIC, AV_DISEASE = 39, 40, 41, 42, 43, 44, 45
ELEMENT_RESIST = {"fire": AV_FIRE, "shock": AV_SHOCK, "frost": AV_FROST, "magic": AV_MAGIC, "poison": AV_POISON,
                  "disease": AV_DISEASE}

# Settings the engine has that the game files (Skyrim.esm .. SkyrimVR.esm) do not override: the defaults compiled into SkyrimVR.exe 1.4.15,
# read from its Setting table (docs/re/COMBAT.md, "Settings").  The export's GMSTs win over these where both exist.
ENGINE_DEFAULTS = {
    # melee target test (+0x7E55E0 cone, +0x631F60 fallback cast)
    "fCombatHitConeAngle": 35.0, "fCombatDeadActorHitConeMult": 2.0, "fObjectHitWeaponReach": 150.0, "fObjectHitTwoHandReach": 112.0,
    "fObjectHitH2HReach": 64.0, "fHitCasterSizeSmall": 12.0, "fMountedAttackRange": 135.0, "fVATSMeleeReachMult": 2.0,
    # damage (+0x3CD7A0, HitData +0x76D400 / +0x76E110 / +0x76F230)
    "fDamageSkillMin": 1.0, "fDamageSkillMax": 3.0, "fDamagePCSkillMin": 1.0, "fDamageWeaponMult": 1.0,
    "fHealthDataValue1": 1.1, "fHealthDataValue6": 1.6, "fSmithingWeaponMax": 10.0, "fPlayerMaxResistance": 85.0,
    "fMaxResistance": 85.0,           # magic/elemental resistance cap in percent (UESP Skyrim:Resistances; not decompiled here)
    # difficulty (GetDifficultyMultiplier +0x3D0A80: health damage only; the ESM sets fDiffMultHPToPCL 3.0)
    "fDiffMultHPToPCVE": 0.5, "fDiffMultHPToPCE": 0.75, "fDiffMultHPToPCN": 1.0, "fDiffMultHPToPCH": 1.5, "fDiffMultHPToPCVH": 2.0, "fDiffMultHPToPCL": 2.5,
    "fDiffMultHPByPCVE": 2.0, "fDiffMultHPByPCE": 1.5, "fDiffMultHPByPCN": 1.0, "fDiffMultHPByPCH": 0.75, "fDiffMultHPByPCVH": 0.5, "fDiffMultHPByPCL": 0.25,
    # block and bash (+0x3CE280, +0x3CE600, +0x3CDE50)
    "fShieldBaseFactor": 0.45, "fShieldScalingFactor": 0.2,       # (the ESM's; the exe's own are 0.08 / 0.25)
    "fStaminaBlockStaggerMult": 5.0,
    "fShieldBashPCMin": 0.1, "fShieldBashPCMax": 0.5, "fShieldBashMin": 0.1, "fShieldBashMax": 0.5,
    "fWeaponBashPCMin": 0.1, "fWeaponBashPCMax": 0.5, "fWeaponBashMin": 0.1, "fWeaponBashMax": 0.5,
    # stagger (+0x3CE390 weapon, +0x3CDFE0 bash, +0x3CE310 block, HandleHit +0x62F270)
    "fStaggerMassMult": 1.0, "fStaggerMassBase": 0.0, "fStaggerMassOffsetMult": 0.15, "fStaggerAttackMult": 0.01, "fStaggerAttackBase": 0.5,
    "fStaggerShieldMult": 1.0, "fStagger1WeapMult": 0.2, "fStagger2WeapMult": 0.5, "fStaggerRecoilingMult": 1.5, "fStaggerRunningMult": 1.5,
    "fStagger1WeapAR": 10.0, "fStaggerDaggerAR": 5.0, "fStagger2WeapAR": 15.0, "fStaggerBowAR": 5.0, "bPlayerAlwaysStaggered": 1,
    # bow (+0x3CE8A0 power, +0x3CE910 speed)
    "fArrowBowMinTime": 0.8, "fBowDrawTime": 1.6667, "fArrowMinPower": 0.35, "fArrowMinVelocity": 0.2,
    # spell cost (+0x3D0B90)
    "fMagicCasterSkillCostBase": 0.005, "fMagicCasterPCSkillCostMult": 1.0, "fMagicCasterPCSkillCostBase": 0.0025,
    "fMagicPCSkillCostScale": 0.65, "fMagicSkillCostScale": 0.5, "fMagicCasterSkillCostMult": 0.5,
    # the NPC combat AI's chances (Actor +0x870xxx, the behaviour trees +0x7FF970 block, +0x8392B0 melee)
    "fCombatAttackChanceMin": 0.05, "fCombatAttackChanceMax": 1.0, "fCombatAttackChanceBlockingMultMin": 0.2, "fCombatAttackChanceBlockingMultMax": 0.67,
    "fCombatAttackChanceBlockingSwingMult": 0.0, "fCombatAttackChanceLastAttackBonus": 1.5, "fCombatAttackChanceLastAttackBonusTime": 5.0,
    "fCombatAttackStrikeAngleMult": 0.67, "fCombatAttackCheckTargetRangeDistance": 512.0,
    "fCombatBlockChanceMin": 0.0, "fCombatBlockChanceMax": 1.0, "fCombatBlockAttackChanceMin": 0.0, "fCombatBlockAttackChanceMax": 1.0,
    "fCombatBlockAttackReachMult": 1.5, "fCombatBlockAttackStrikeAngleMult": 1.25, "fCombatBlockStartDistanceMin": 32.0, "fCombatBlockStartDistanceMax": 192.0,
    "fCombatBlockStopDistanceMin": 128.0, "fCombatBlockStopDistanceMax": 384.0, "fCombatBlockTimeMin": 4.0, "fCombatBlockTimeMid": 8.0, "fCombatBlockTimeMax": 10000.0,
    "fCombatBlockMaxTargetRetreatVelocity": 128.0, "fCombatAnticipateTime": 0.5,
    "fCombatBashChanceMin": 0.025, "fCombatBashChanceMax": 0.2, "fCombatBashTargetBlockingMult": 0.0,
    "fCombatCircleChanceMin": 0.0, "fCombatCircleChanceMax": 0.75, "fCombatCircleAngleMin": 30.0, "fCombatCircleAngleMax": 90.0, "fCombatCircleAnglePlayerMult": 0.75,
    "fCombatFallbackChanceMin": 0.0, "fCombatFallbackChanceMax": 0.5, "fCombatFallbackDistanceMin": 96.0, "fCombatFallbackDistanceMax": 256.0,
    "fCombatFallbackWaitTimeMin": 0.75, "fCombatFallbackWaitTimeMax": 1.5, "fCombatBackoffChance": 0.25,
    # not engine settings: the arena's own bookkeeping, sourced
    "fXPPerSkillRank": 1.0,           # character XP per skill point gained (UESP Skyrim:Leveling)
    "iBaseAttribute": 100,            # the player's health, magicka and stamina at level 1 (UESP Skyrim:Leveling)
}
AI_TREE_IDLE = 0.25   # s: the melee and block behaviour trees' idle node ("Attack Idle", "Block Idle"): a chance node is rolled about this often
UNARMED_EDID = "Unarmed"
# Actor bound radius when a bound is empty (+0x60A590)
EMPTY_BOUND_RADIUS = 16.0
# The fallback cast meets a body's collision (its bones, the character controller), not its bound: measured in the game (combat-fx-re1) the cast's
# edge straight ahead is 182-185 units from the feet, = fObjectHitWeaponReach 150 + fHitCasterSizeSmall 12 + ~22
CAST_BODY_DEPTH = 22.0
# The weapon-type keywords the conditional damage perks test (crExtraDamage*: x1.12/x1.5 unless a two-hander)
WEAPTYPE_KEYWORDS = {"0006D930": "warhammer", "0006D931": "greatsword", "0006D932": "battleaxe"}

# Sneak attack multiplier GMST by weapon animation type (WEAP DNAM byte 0); bows use the sneaking bonus (x2).
SNEAK_GMST = {1: "fCombatSneak1HSwordMult", 2: "fCombatSneak1HDaggerMult", 3: "fCombatSneak1HAxeMult",
              4: "fCombatSneak1HMaceMult", 5: "fCombatSneak2HSwordMult", 6: "fCombatSneak2HAxeMult",
              0: "fCombatSneakHandMult", 7: "fCombatDamageBonusSneakingMult", 9: "fCombatDamageBonusSneakingMult"}
# Blocking and sneak-attack multipliers by animation type are separate from the damage multipliers below.
POWER_ATTACK_DAMAGE = {"single": 2.0, "dual": 1.5, "bash": 0.5, "power_bash": 1.5, "unarmed": 2.0}  # UESP Skyrim:Combat
POWER_ATTACK_STAGGER = {"single": 1.0, "dual": 1.0, "bash": 0.5, "power_bash": 1.5, "unarmed": 0.5}




class Rules:
    def __init__(self, data):
        self.d = data
        self.gmst = data.get("gmst", {})
        self.rng = random.Random(0)

    @classmethod
    def load(cls, path):
        return cls(json.loads(Path(path).read_text()))

    # --- settings -------------------------------------------------------------------------------------------
    def g(self, name):
        if name in self.gmst:
            return float(self.gmst[name])
        if name in ENGINE_DEFAULTS:
            return float(ENGINE_DEFAULTS[name])
        raise KeyError(f"game setting {name} is neither in the export nor in ENGINE_DEFAULTS")

    # --- weapons --------------------------------------------------------------------------------------------
    def skill_damage_mult(self, skill, pc=True):
        """The weapon skill's damage multiplier (+0x3CD6F0): fDamage[PC]SkillMin + (Max - Min) x skill/100.  Player: 1 -> fDamagePCSkillMax (the ESM's
        1.5); NPCs: fDamageSkillMin 1 -> fDamageSkillMax 3 (the exe's), i.e. +2% a point."""
        lo, hi = (self.g("fDamagePCSkillMin"), self.g("fDamagePCSkillMax")) if pc else (self.g("fDamageSkillMin"), self.g("fDamageSkillMax"))
        return lo + (hi - lo) * max(0.0, min(100.0, skill)) / 100.0

    def temper_bonus(self, item_health=1.0):
        """Damage a tempered weapon adds before the skill (+0x3D0850): max(0, (health - fHealthDataValue1) / (fHealthDataValue6 - fHealthDataValue1)
        x (fSmithingWeaponMax - 1) + 1): 0 untempered (1.0), 1 Fine (1.1) .. 10 Legendary (1.6)."""
        lo, hi = self.g("fHealthDataValue1"), self.g("fHealthDataValue6")
        return max(0.0, (item_health - lo) / (hi - lo) * (self.g("fSmithingWeaponMax") - 1.0) + 1.0)

    def weapon_damage(self, base, skill=0, pc=True, perk_mult=1.0, power=None, sneak_mult=1.0, tempering=0.0, attack_mult=None, item_health=None,
                      melee_damage_av=0.0):
        """One hit before the target's armour (+0x3CD7A0 and HitData::Populate +0x76D400): ((base + ammo) x fDamageWeaponMult + temper) x skill
        x the attack data's damage mult + the MeleeDamage actor value; x perks (entry points 0 / 28 / 35) x sneak.  `power` is a POWER_ATTACK_DAMAGE
        key (the humanoid races' ATKD damage mults) or None; `attack_mult` overrides it with an ATKD's own damage_mult.  `tempering` adds flat
        damage (the old interface); `item_health` (1.0 .. 1.6) gives the engine's temper bonus."""
        m = attack_mult if attack_mult is not None else (POWER_ATTACK_DAMAGE[power] if power else 1.0)
        t = tempering + (self.temper_bonus(item_health) if item_health is not None else 0.0)
        return ((base * self.g("fDamageWeaponMult") + t) * self.skill_damage_mult(skill, pc) * m + melee_damage_av) * perk_mult * sneak_mult

    def sneak_multiplier(self, anim_type, assassins_blade=False):
        """Sneak attack damage multiplier of a weapon type (x3 one-handed, x2 two-handed/bows/unarmed); the
        dagger perk (Assassin's Blade) makes it x15 in place of x3, stated by the caller."""
        if assassins_blade and anim_type == 2:
            return 15.0
        return self.g(SNEAK_GMST[anim_type])

    def critical_damage(self, base_damage):
        """Extra damage of a critical hit that ignores armour: floor(base x 0.5) unless the weapon overrides it
        (WEAP crit_damage; UESP Skyrim:Damage)."""
        return math.floor(base_damage * 0.5)

    def power_attack_stamina(self, weapon_weight, perk_reduction=0.0, dual=False):
        """(fStaminaAttackWeaponBase + weight x fStaminaAttackWeaponMult) x fPowerAttackStaminaPenalty, i.e.
        (40 + 2 x weight) as UESP states it; dual-wield power attacks cost half each."""
        c = (self.g("fStaminaAttackWeaponBase") + weapon_weight * self.g("fStaminaAttackWeaponMult")) \
            * self.g("fPowerAttackStaminaPenalty") * (1.0 - perk_reduction)
        return c * (0.5 if dual else 1.0)

    def sprint_stamina_per_second(self, carried_weight):
        return self.g("fSprintStaminaDrainMult") * (self.g("fSprintStaminaWeightBase")
                                                    + self.g("fSprintStaminaWeightMult") * carried_weight)

    def bash_stamina(self, power=False):
        return self.g("fStaminaPowerBashBase" if power else "fStaminaBashBase")

    def stagger_magnitude(self, weapon_stagger, power=None):
        """The attacker's side of a weapon stagger: the weapon's stagger x the attack data's (POWER_ATTACK_STAGGER: power 1, bash 0.5, power
        bash 1.5; a light attack's is 0).  stagger_weapon() turns it into what the target gets."""
        return weapon_stagger * (POWER_ATTACK_STAGGER[power] if power else 1.0)

    def stagger_weapon(self, weapon_stagger, attack_stagger, target_mass=1.0, target_is_player=False, bow_bonus=0.0):
        """Stagger magnitude of a weapon hit (+0x3CE390): 1/(mass x fStaggerMassMult + fStaggerMassBase) x weapon stagger x attack stagger
        - max(0, (mass - fStaggerMassOffsetBase) x fStaggerMassOffsetMult); the player's mass counts x fStaggerPlayerMassMult (2.5).  <= 0: none."""
        mass = target_mass * (self.g("fStaggerPlayerMassMult") if target_is_player else 1.0)
        den = self.g("fStaggerMassMult") * mass + self.g("fStaggerMassBase")
        inv = 1.0 / den if abs(den) > 1e-4 else 1.0
        off = max(0.0, (mass - self.g("fStaggerMassOffsetBase")) * self.g("fStaggerMassOffsetMult"))
        return inv * weapon_stagger * attack_stagger + bow_bonus - off

    def stagger_block_item(self, shield_rating=None, weapon_class=None):
        """What a blocker holds up against a stagger (+0x76DDD0): its shield's rating, else its drawn weapon's class AR (fStagger1WeapAR 10,
        dagger 5, two-handed 15, bow 5), else 0."""
        if shield_rating is not None:
            return float(shield_rating)
        return {"onehand": self.g("fStagger1WeapAR"), "dagger": self.g("fStaggerDaggerAR"), "twohand": self.g("fStagger2WeapAR"),
                "bow": self.g("fStaggerBowAR")}.get(weapon_class, 0.0)

    def stagger_blocked(self, magnitude, block_item, block_skill, target_mass=1.0):
        """A blocked hit's stagger (+0x76DDD0 / +0x3CE310): magnitude - (fStaggerBlockAttackShieldMult x item + fStaggerBlockAttackShieldBase
        + fStaggerBlockMult x Block + fStaggerBlockBase + the mass offset), floored at fStaggerMin (0).  A blocked hit skips the stagger chance
        roll, so anything left over staggers the blocker (a blocked power attack still rocks you)."""
        if magnitude <= 0.0:
            return magnitude
        off = max(0.0, (target_mass - self.g("fStaggerMassOffsetBase")) * self.g("fStaggerMassOffsetMult"))
        red = (self.g("fStaggerBlockAttackShieldMult") * block_item + self.g("fStaggerBlockAttackShieldBase")
               + self.g("fStaggerBlockMult") * block_skill + self.g("fStaggerBlockBase") + off)
        return max(self.g("fStaggerMin"), magnitude - red)

    def stagger_bash(self, block_skill, target_mass=1.0, attack_stagger=0.5, attacker_item="shield", target_recoiling=False,
                     target_running=False, target_blocking=False):
        """Stagger magnitude of a bash (+0x3CDFE0): 1/(mass x fStaggerMassMult + base) x (Block x fStaggerAttackMult + fStaggerAttackBase)
        x (fStaggerRecoilingMult if the target recoils) x (fStaggerRunningMult if it runs) x (fStaggerBlockingMult if it blocks: 0 in the ESM)
        x the bashing item's (fStaggerShieldMult 1 shield, fStagger2WeapMult 0.5 two-hander/bow, fStagger1WeapMult 0.2 one-hander, 1 empty)
        x the ATKD's stagger (bashStart 0.5, bashPowerStart 1.5); at least fStaggerMin."""
        item = {"shield": self.g("fStaggerShieldMult"), "twohand": self.g("fStagger2WeapMult"), "bow": self.g("fStagger2WeapMult"),
                "onehand": self.g("fStagger1WeapMult"), "dagger": self.g("fStagger1WeapMult")}.get(attacker_item, 1.0)
        st = (self.g("fStaggerRecoilingMult") if target_recoiling else 1.0) * (self.g("fStaggerRunningMult") if target_running else 1.0) \
            * (self.g("fStaggerBlockingMult") if target_blocking else 1.0)
        den = target_mass * self.g("fStaggerMassMult") + self.g("fStaggerMassBase")
        mag = (1.0 / den if abs(den) > 1e-4 else 1.0) * (block_skill * self.g("fStaggerAttackMult") + self.g("fStaggerAttackBase")) * st * item * attack_stagger
        return max(self.g("fStaggerMin"), mag)

    def stagger_chance(self, target_is_player=False, blocked=False, bash=False, ranged=False):
        """The chance a positive stagger is played (HandleHit +0x62F270): always for the player (bPlayerAlwaysStaggered), a blocked hit, a bash
        or a ranged weapon; an unblocked melee hit on an NPC only iStaggerAttackChance % (the ESM's 50) of the time."""
        if (target_is_player and self.g("bPlayerAlwaysStaggered")) or blocked or bash or ranged:
            return 1.0
        return self.g("iStaggerAttackChance") / 100.0

    # --- armour ---------------------------------------------------------------------------------------------
    def armor_piece_rating(self, base_rating, skill=0, pc=True, perk_mult=1.0):
        """One piece: ceil(base x (1 + (max-1) x skill/100)) x perks; max = fArmorRatingPCMax (1.4) for the
        player, fArmorRatingMax (2.5) for NPCs (UESP Skyrim:Armor: 0.4 and 1.5 per 100 skill)."""
        top = self.g("fArmorRatingPCMax") if pc else self.g("fArmorRatingMax")
        return math.ceil(base_rating * (1.0 + (top - 1.0) * max(0.0, min(100.0, skill)) / 100.0) - 1e-9) * perk_mult

    def armor_reduction(self, ratings, bonus_rating=0.0, ignore=0.0):
        """Fraction of physical damage removed by a set of worn pieces (ratings after skill/perks): each piece
        adds fArmorBaseFactor (3%) and the summed rating fArmorScalingFactor (0.12% per point), capped at
        fMaxArmorRating (80%).  `ignore` is the share of the rating the attacker bypasses (armour penetration)."""
        pieces = len(ratings)
        pct = (sum(ratings) + bonus_rating) * (1.0 - ignore) * self.g("fArmorScalingFactor") \
            + pieces * self.g("fArmorBaseFactor") * 100.0
        return min(self.g("fMaxArmorRating"), pct) / 100.0

    def damage_after_armor(self, damage, ratings, bonus_rating=0.0, ignore=0.0):
        return damage * (1.0 - self.armor_reduction(ratings, bonus_rating, ignore))

    # --- blocking and bashing -------------------------------------------------------------------------------
    def block_fraction(self, block_skill, shield_rating=None, enemy_weapon_damage=0.0, power_attack=False,
                       perks=False, shield_perks=0.0, bare_hands=False):
        """Share of a hit a block takes off (+0x3CE280, called from +0x76E110).  skill factor f = 1 + (fArmorRatingMax - fArmorRatingBase) x Block/100
        (1 + 1.5 Block/100).  Shield: (f + ShieldPerks AV) x rating x fShieldScalingFactor/100 + fShieldBaseFactor; a weapon (or bare hands):
        f x the ATTACKING weapon's base damage x fBlockWeaponScaling/100 + fBlockWeaponBase (the hit's weapon, HitData+0x30, not the blocker's).
        x fBlockPowerAttackMult against a power attack; then perk entry 39; capped at fPlayerMaxResistance (85%) -- fBlockMax is not read here."""
        f = (self.g("fArmorRatingMax") - self.g("fArmorRatingBase")) * block_skill / 100.0 + self.g("fArmorRatingBase")
        if shield_rating is not None and not bare_hands:
            pb = (f + shield_perks) * shield_rating * self.g("fShieldScalingFactor") / 100.0 + self.g("fShieldBaseFactor")
        else:
            pb = f * enemy_weapon_damage * self.g("fBlockWeaponScaling") / 100.0 + self.g("fBlockWeaponBase")
        if power_attack:
            pb *= self.g("fBlockPowerAttackMult")
        return min(self.g("fPlayerMaxResistance") / 100.0, pb)

    def block_stamina(self, blocked_damage, stagger=0.0):
        """Stamina a blocked hit costs the blocker (+0x3CE600): percentBlocked x the hit's physical damage (before armour) x fStaminaBlockDmgMult
        + fStaminaBlockStaggerMult x the hit's stagger + fStaminaBlockBase.  `blocked_damage` = percentBlocked x physical damage."""
        return blocked_damage * self.g("fStaminaBlockDmgMult") + self.g("fStaminaBlockStaggerMult") * max(0.0, stagger) + self.g("fStaminaBlockBase")

    def bash_damage(self, base, block_skill, shield=False, pc=True, power=None, attack_mult=None):
        """A bash's damage (+0x3CDE50 x HitData's ATKD damage mult): the item (shield rating, else the bashing weapon's base damage, 1 if empty)
        x (min + Block/100 x (max - min)) with fShieldBash[PC]Min/Max or fWeaponBash[PC]Min/Max, x the bash ATKD's damage mult (bashStart 0.5,
        bashPowerStart 1.5).  (UESP's '0.5 x' is the ATKD's.)"""
        w = "Shield" if shield else "Weapon"
        lo_k, hi_k = (f"f{w}BashPCMin", f"f{w}BashPCMax") if pc else (f"f{w}BashMin", f"f{w}BashMax")
        lo, hi = self.g(lo_k), self.g(hi_k)
        m = attack_mult if attack_mult is not None else (POWER_ATTACK_DAMAGE["power_bash"] if power == "power_bash" else POWER_ATTACK_DAMAGE["bash"])
        return base * (lo + block_skill / 100.0 * (hi - lo)) * m

    # --- bows -----------------------------------------------------------------------------------------------
    def draw_fraction(self, hold_seconds, bow_speed=1.0, speed_mult=1.0):
        """Bow power from the time drawn (+0x3CE8A0): fArrowMinPower (0.35) until fArrowBowMinTime (0.8 s), then linear to 1 over
        (fBowDrawTime - fArrowBowMinTime) / bow speed (0.867 s at speed 1)."""
        t = hold_seconds - self.g("fArrowBowMinTime")
        lo = self.g("fArrowMinPower")
        if t <= 0.0:
            return lo
        s = bow_speed * speed_mult
        span = (self.g("fBowDrawTime") - self.g("fArrowBowMinTime")) / (s if s > 0 else 1.0)
        return 1.0 if t >= span else t / span * (1.0 - lo) + lo

    def arrow_speed_mult(self, power):
        """An arrow's launch speed as a share of its projectile's (+0x3CE910): fArrowMinVelocity (0.2) at minimum power .. 1 at full."""
        lo = self.g("fArrowMinPower")
        v = self.g("fArrowMinVelocity")
        return (power - lo) / (1.0 - lo) * (1.0 - v) + v

    def bow_damage(self, bow_damage, arrow_damage, skill=0, hold_seconds=10.0, bow_speed=1.0, pc=True,
                   perk_mult=1.0, sneak_mult=1.0):
        """(bow + arrow damage) x skill x draw x perks (Overdraw etc. in perk_mult) x sneak."""
        return (bow_damage + arrow_damage) * self.skill_damage_mult(skill, pc) \
            * self.draw_fraction(hold_seconds, bow_speed) * perk_mult * sneak_mult

    # --- spells ---------------------------------------------------------------------------------------------
    def spell_effects(self, spell_id):
        s = self.d["spel"].get(spell_id) or self.d["ench"].get(spell_id) or {}
        return s.get("effects", [])

    def actor_resistances(self, race_id, extra_spells=(), extra_resist=None):
        """Resistance/weakness percentages by actor value index from the race's abilities (RACE spells) and any
        extra ability spells (e.g. an NPC's SPLO): the sum of their value-modifier magnitudes on AV 39..45.
        Positive resists, negative is weakness.  extra_resist adds {av: percent} from gear/enchantments."""
        out = {}
        spells = list(self.d["race"].get(race_id, {}).get("spells", [])) + list(extra_spells)
        for sid in spells:
            sp = self.d["spel"].get(sid)
            if not sp or sp.get("spell_type") != "ability":
                continue
            for e in sp.get("effects", []):
                m = self.d["mgef"].get(e["mgef"], {})
                if m.get("archetype") == "value_modifier" and m.get("av") in range(39, 46):
                    # a 'weakness' effect is a detrimental value modifier with a positive magnitude
                    sign = -1.0 if "detrimental" in m.get("flag_names", []) else 1.0
                    out[m["av"]] = out.get(m["av"], 0.0) + sign * e["magnitude"]
        for av, v in (extra_resist or {}).items():
            out[av] = out.get(av, 0.0) + v
        return out

    def resist_multiplier(self, resist_percent):
        """Damage taken after resistance: 1 - r/100 with r capped at fMaxResistance (85); weakness (r < 0) adds."""
        return 1.0 - min(resist_percent, self.g("fMaxResistance")) / 100.0

    def spell_damage(self, magnitude, resist_percent=0.0, perk_mult=1.0, dual_cast=False, magic_resist=0.0):
        """Damage of one hit/second of a damage spell: magnitude x perks x dual cast x (1 - resist) x
        (1 - magic resistance) (UESP Skyrim:Resistances: elemental and generic magic resistance multiply)."""
        dual = self.g("fMagicDualCastingEffectivenessBase") if dual_cast else 1.0
        # fMagicDualCastingEffectivenessBase 2.2 is the engine's dual-cast magnitude factor (x2 in the UI; the
        # Impact perk only adds the stagger); the caller can pass the perk's multiplier in perk_mult.
        return magnitude * perk_mult * dual * self.resist_multiplier(resist_percent) * self.resist_multiplier(magic_resist)

    def spell_cost(self, base_cost, skill=0, pc=True, perk_mult=1.0, dual_cast=False):
        """Magicka cost (+0x3D0B90): base x (1 - (fMagicCaster[PC]SkillCostBase x skill) ^ fMagic[PC]SkillCostScale) x fMagicCaster[PC]SkillCostMult,
        x perks x the dual-cast factor.  Player (ESM): 0.0025, ^0.65, x1 -> Firebolt 41 at Destruction 15 = 36.15 (the game logged 36.49);
        NPCs: 0.005, ^0.5, x0.5."""
        if pc:
            base_k, scale, mult = self.g("fMagicCasterPCSkillCostBase"), self.g("fMagicPCSkillCostScale"), self.g("fMagicCasterPCSkillCostMult")
        else:
            base_k, scale, mult = self.g("fMagicCasterSkillCostBase"), self.g("fMagicSkillCostScale"), self.g("fMagicCasterSkillCostMult")
        red = 1.0 - (base_k * max(0.0, skill)) ** scale
        return base_cost * red * mult * perk_mult * (self.g("fMagicDualCastingCostMult") if dual_cast else 1.0)

    # --- melee: the engine's target test (docs/re/COMBAT.md "Melee hit detection") ----------------------------------------
    def actor_scale(self, race_id=None, female=False, npc_height=1.0, ref_scale=1.0):
        """An actor's scale (+0x29E390, TESNPC +0x375F90): the reference's scale x the race's height for its sex x the NPC's own height (NAM6)."""
        h = (self.d.get("race", {}).get(race_id) or {}).get("height") or [1.0, 1.0]
        return float(ref_scale) * float(h[1 if female else 0] or 1.0) * float(npc_height or 1.0)

    def actor_radius(self, bounds=None, scale=1.0):
        """The radius the melee range subtracts per actor (+0x60A590): the bound's max y x scale, 16 if the bound is empty (an NPC_ OBND,
        the player's -22 -14 0 22 14 128: 14)."""
        if bounds and len(bounds) >= 6 and bounds[4] - bounds[1] > 0:
            return float(bounds[4]) * scale
        return EMPTY_BOUND_RADIUS

    def melee_reach(self, weapon_reach=None, scale=1.0, bash=False, unarmed_reach=None):
        """GetReach (+0x62CCC0): fCombatBashReach while bashing, else fCombatDistance x the weapon's reach field, else (no weapon) the race's
        unarmed reach; x the actor's scale.  Measured from the edge: melee_in_range() takes off both radii."""
        if bash:
            r = self.g("fCombatBashReach")
        elif weapon_reach is not None:
            r = self.g("fCombatDistance") * weapon_reach
        else:
            r = float(unarmed_reach or 0.0)
        return r * scale

    @staticmethod
    def melee_in_range(dist3d, reach, r_attacker, r_target):
        """+0x7E5980: the 3D distance between the two references' positions (feet) minus both radii (+0x7E5D10) <= reach."""
        return dist3d - (r_attacker + r_target) <= reach

    def melee_in_cone(self, bearing_deg, strike_angle=None, attack_angle=0.0, mult=1.0, target_dead=False):
        """+0x7E6EA0: |heading + attack angle - bearing to the target| <= strike angle x mult (degrees), with the attack data's strike angle
        (humanoid light attackStart 50, power attacks and bashes 35; draugr 60, bear 45, wolf 35) or fCombatHitConeAngle (35) without one;
        a dead target fCombatDeadActorHitConeMult (2) times as wide.  `bearing_deg` is off the heading, clockwise positive."""
        lim = (self.g("fCombatHitConeAngle") if strike_angle is None else strike_angle) * mult
        d = abs((attack_angle - bearing_deg + 180.0) % 360.0 - 180.0)
        return d <= lim or (target_dead and d <= self.g("fCombatDeadActorHitConeMult") * lim)

    def melee_cast_length(self, weapon_class):
        """The fallback sphere cast's length (+0x631F60): fObjectHitTwoHandReach (112) for a two-hander, fObjectHitH2HReach (64) unarmed,
        fObjectHitWeaponReach (150) otherwise; its sphere's radius is fHitCasterSizeSmall (12)."""
        if weapon_class == "twohand":
            return self.g("fObjectHitTwoHandReach")
        if weapon_class in (None, "none", "creature", "hand_to_hand"):
            return self.g("fObjectHitH2HReach")
        return self.g("fObjectHitWeaponReach")

    def melee_cast_hits(self, forward, lateral, length, r_target):
        """The fallback: a sphere (fHitCasterSizeSmall) swept from the eye along the eye vector (VR: the body's heading and pitch) for `length`
        hits a target body of radius r_target whose centre is `forward` ahead and `lateral` to the side (units, horizontal)."""
        rc = self.g("fHitCasterSizeSmall") + max(r_target, CAST_BODY_DEPTH)
        return abs(lateral) <= rc and -rc <= forward <= length + rc

    # --- difficulty and the NPCs' damage perks --------------------------------------------------------------------------------
    DIFFICULTY_KEYS = ["VE", "E", "N", "H", "VH", "L"]
    DIFFICULTY_NAMES = ["novice", "apprentice", "adept", "expert", "master", "legendary"]

    def difficulty(self, name):
        """(damage dealt by the player x, damage taken by the player x) at a difficulty (GetDifficultyMultiplier +0x3D0A80: health only)."""
        k = self.DIFFICULTY_KEYS[self.DIFFICULTY_NAMES.index(name)]
        return self.g(f"fDiffMultHPByPC{k}"), self.g(f"fDiffMultHPToPC{k}")

    def attack_damage_perk_mult(self, perk_ids, weapon_id=None, weapon_type=None):
        """The product of an actor's perk entry point 35 (Mod Attack Damage, HitData +0x76F230) 'multiply' effects whose conditions hold:
        unconditional ones (crNerfDamage05: x0.5 on the level-1 bandits) and the weapon-tab HasKeyword(WeapType*) ones (crExtraDamage0112:
        x1.12 unless a greatsword/battleaxe/warhammer, x1.0 with one).  An effect with any other condition is left out (not modelled)."""
        kws = set((self.d.get("weap", {}).get(weapon_id) or {}).get("keywords", [])) if weapon_id else set()
        if not kws and weapon_type:
            kws = {k for k, v in WEAPTYPE_KEYWORDS.items() if v in weapon_type}
        mult = 1.0
        for pid in perk_ids or []:
            for e in (self.d.get("perk", {}).get(pid) or {}).get("effects", []):
                if e.get("type") != 2 or e.get("entry_point") != 35 or e.get("function_name") != "multiply":
                    continue
                conds = e.get("conditions") or []
                if any(c.get("func") != 560 or c.get("p1") not in WEAPTYPE_KEYWORDS for c in conds):
                    continue
                ok, any_or, res_or = True, False, False
                for c in conds:
                    has = 1.0 if c["p1"] in kws else 0.0
                    r = has == c.get("value", 1.0) if c.get("op", 0) == 0 else has != c.get("value", 1.0)
                    if c.get("or"):
                        any_or, res_or = True, res_or or r
                    else:
                        ok = ok and r
                if ok and (not any_or or res_or):
                    mult *= float(e.get("value", 1.0))
        return mult

    # --- the NPC combat AI's chances (docs/re/COMBAT.md "NPC combat AI") --------------------------------------------------------
    @staticmethod
    def lerp(lo, hi, x):
        return (hi - lo) * x + lo

    def ai_attack_chance(self, offensive, defensive, self_blocking=False, target_attacking=False, target_staggered=False,
                         staggered_mults=(0.0, 0.0), since_last_attack=0.0):
        """The melee tree's "Attack" chance, rolled once a tree cycle (+0x870CC0): lerp(fCombatAttackChanceMin 0.05, Max 1, offensive mult);
        x max(CSTY attack/power-attack staggered mults) if the target staggers or recoils; else if itself blocking: x fCombatAttackChanceBlockingSwingMult
        (0) while the target winds up or swings, x lerp(0.67, 0.2, defensive) otherwise; x 1 -> fCombatAttackChanceLastAttackBonus (1.5) over the
        fCombatAttackChanceLastAttackBonusTime (5 s) since its last attack."""
        p = self.lerp(self.g("fCombatAttackChanceMin"), self.g("fCombatAttackChanceMax"), offensive)
        if target_staggered:
            p *= max(staggered_mults)
        elif self_blocking:
            p *= self.g("fCombatAttackChanceBlockingSwingMult") if target_attacking else \
                self.lerp(self.g("fCombatAttackChanceBlockingMultMax"), self.g("fCombatAttackChanceBlockingMultMin"), defensive)
        bt = self.g("fCombatAttackChanceLastAttackBonusTime")
        x = min(max(since_last_attack, 0.0), bt) / bt
        return p * self.lerp(1.0, self.g("fCombatAttackChanceLastAttackBonus"), x)

    def ai_block_attack_chance(self, defensive):
        """"Block Attack" (+0x870EE0): lerp(fCombatBlockAttackChanceMin 0, Max 1, defensive mult), rolled a tree cycle while the target winds up."""
        return self.lerp(self.g("fCombatBlockAttackChanceMin"), self.g("fCombatBlockAttackChanceMax"), defensive)

    def ai_block_chance(self, defensive, has_shield):
        """"Block" (+0x870F10): lerp(fCombatBlockChanceMin 0, Max 1, defensive mult) x fCombatBlockChanceWeaponMult (0.25) without a shield."""
        return self.lerp(self.g("fCombatBlockChanceMin"), self.g("fCombatBlockChanceMax"), defensive) * (1.0 if has_shield else self.g("fCombatBlockChanceWeaponMult"))

    def ai_block_time(self, defensive):
        """How long a "Block" holds (+0x871090): x = 2 x defensive - 1; x <= 0: lerp(fCombatBlockTimeMin 4, Mid 8, x + 1); else lerp(Mid, Max 10000, x)."""
        x = 2.0 * defensive - 1.0
        lo, mid, hi = self.g("fCombatBlockTimeMin"), self.g("fCombatBlockTimeMid"), self.g("fCombatBlockTimeMax")
        return (hi - mid) * x + mid if x > 0.0 else (mid - lo) * (x + 1.0) + lo

    def ai_block_start_distance(self, defensive, radii, target_reach):
        """"Block" starts when the target is predicted (fCombatAnticipateTime 0.5 s ahead) within this (+0x870F70): lerp(32, 192, defensive) + both radii
        + the target's weapon reach."""
        return self.lerp(self.g("fCombatBlockStartDistanceMin"), self.g("fCombatBlockStartDistanceMax"), defensive) + radii + target_reach

    def ai_bash_chance(self, defensive, bash_mult, situation_mult=1.0):
        """A bash out of a block (+0x8710D0): lerp(fCombatBashChanceMin 0.025, Max 0.2, defensive) x CSTY bash mult x the situation's (recoiling target:
        bash recoil mult; its power attack: bash power-attack mult; its attack: bash attack mult; it blocks facing us: fCombatBashTargetBlockingMult 0)."""
        return self.lerp(self.g("fCombatBashChanceMin"), self.g("fCombatBashChanceMax"), defensive) * bash_mult * situation_mult

    def ai_circle_chance(self, circle_mult):
        return self.lerp(self.g("fCombatCircleChanceMin"), self.g("fCombatCircleChanceMax"), circle_mult)

    def ai_fallback_chance(self, fallback_mult):
        return self.lerp(self.g("fCombatFallbackChanceMin"), self.g("fCombatFallbackChanceMax"), fallback_mult)

    def attack_stamina(self, weapon_weight=None, power=False, bash=False, stamina_mult=1.0):
        """An attack's stamina cost (+0x3CE510), paid at its hit frame (+0x6307D0): a bash fStaminaBashBase (35; power bash fStaminaPowerBashBase 55),
        a power attack (weight x fStaminaAttackWeaponMult + fStaminaAttackWeaponBase) x fPowerAttackStaminaPenalty (unarmed weight 1), a light attack 0;
        x the ATKD's stamina mult (dual-wield power 0.5)."""
        if bash:
            return self.g("fStaminaPowerBashBase" if power else "fStaminaBashBase") * stamina_mult
        if not power:
            return 0.0
        w = 1.0 if weapon_weight is None else weapon_weight
        return (w * self.g("fStaminaAttackWeaponMult") + self.g("fStaminaAttackWeaponBase")) * self.g("fPowerAttackStaminaPenalty") * stamina_mult

    @staticmethod
    def attack_allowed(cost, stamina):
        """+0x646020: an attack with a stamina cost is refused only when the stamina is already <= 0 (not when it is below the cost)."""
        return cost <= 0.0 or stamina > 0.0

    # --- skills, XP and levels -------------------------------------------------------------------------------
    def avif(self, skill):
        for v in self.d["avif"].values():
            if v.get("edid") in (skill, "AV" + skill):
                return v
        raise KeyError(skill)

    def skill_xp_to_reach(self, skill, level):
        """Skill XP needed to go from level-1 to `level`: improve_mult x (level-1)^fSkillUseCurve + improve_offset
        (UESP Skyrim:Leveling, which marks the exponent form as needing verification)."""
        a = self.avif(skill)
        return a["improve_mult"] * (level - 1) ** self.g("fSkillUseCurve") + a["improve_offset"]

    def skill_xp_from_use(self, skill, base_amount):
        """Skill XP of one use: use_mult x base amount + use_offset (the amount is the action's own: the
        weapon's base damage for hits, fSneakAttackSkillUsageMelee for sneak attacks, spell cost for spells...)."""
        a = self.avif(skill)
        return a["use_mult"] * base_amount + a["use_offset"]

    def level_xp_needed(self, level):
        """XP to go from `level` to level+1: fXPLevelUpBase + fXPLevelUpMult x level (75 + 25 L)."""
        return self.g("fXPLevelUpBase") + self.g("fXPLevelUpMult") * level

    def total_xp_for_level(self, level):
        return sum(self.level_xp_needed(l) for l in range(1, level))

    def level_from_xp(self, xp):
        lvl = 1
        while xp >= self.level_xp_needed(lvl):
            xp -= self.level_xp_needed(lvl)
            lvl += 1
        return lvl

    def xp_for_skill_gain(self, new_skill_level):
        """Character XP when a skill reaches `new_skill_level`: that level x fXPPerSkillRank."""
        return new_skill_level * self.g("fXPPerSkillRank")

    def character_level_from_skills(self, start_skills, skills):
        """Character level of a player whose skills rose from start_skills to skills (dicts by name); XP is the
        sum over every skill point gained of the level it reached, as the game awards it."""
        xp = 0.0
        for k, v in skills.items():
            for lv in range(int(start_skills.get(k, 15)) + 1, int(v) + 1):
                xp += self.xp_for_skill_gain(lv)
        return self.level_from_xp(xp)

    def player_attributes(self, level_choices, race_bonus=(0, 0, 0)):
        """Player health/magicka/stamina: iBaseAttribute (100) + iAVDhmsLevelUp (10) per level in the chosen
        attribute (+ fPCHealthLevelBonus per level for health).  level_choices: a list of 'health'/'magicka'/'stamina'
        for levels 2.. ; race_bonus adds to each (e.g. a racial ability)."""
        base = self.g("iBaseAttribute")
        up = self.g("iAVDhmsLevelUp")
        h, m, s = base + race_bonus[0], base + race_bonus[1], base + race_bonus[2]
        for c in level_choices:
            if c == "health":
                h += up
            elif c == "magicka":
                m += up
            else:
                s += up
        h += self.g("fPCHealthLevelBonus") * len(level_choices)
        return {"health": h, "magicka": m, "stamina": s}

    # --- actors (NPC_) --------------------------------------------------------------------------------------
    def resolve_npc(self, npc_id):
        """The effective NPC after template inheritance: the record plus, per template flag, the fields the
        template supplies (stats: level/class/skills/offsets/DNAM; traits: race; spells; ai_data: combat style;
        inventory; attack_data).  Returns (merged dict, chain of ids)."""
        npc = dict(self.d["npc_"][npc_id])
        chain = [npc_id]
        cur = npc_id
        seen = {npc_id}
        while True:
            c = self.d["npc_"][cur]
            tp, fl = c.get("template"), c.get("template_flags", 0)
            if not tp or tp not in self.d["npc_"] or tp in seen:
                break
            t = self.d["npc_"][tp]
            if tp not in self.d["npc_"]:
                break
            groups = {0x1: ["race", "height", "weight_npc"], 0x2: ["level", "level_is_mult", "calc_min", "calc_max", "class", "skills",
                                           "skill_offsets", "health_offset", "magicka_offset", "stamina_offset",
                                           "dnam_health", "dnam_magicka", "dnam_stamina", "speed_mult"],
                      0x8: ["spells"], 0x10: ["combat_style", "ai"], 0x100: ["items", "outfit"],
                      0x800: ["attack_race", "attack_data"], 0x1000: ["keywords"]}
            for bit, fields in groups.items():
                if fl & bit:
                    for f in fields:
                        if f in t:
                            npc[f] = t[f]
            seen.add(tp)
            chain.append(tp)
            cur = tp
        return npc, chain

    def npc_level(self, npc, player_level):
        """NPC level for a player level: fixed, or player_level x level-mult clamped to calc_min..calc_max
        (calc_max 0 = no cap; UESP/CK 'PC Level Mult' with Min/Max)."""
        if npc.get("level_is_mult"):
            lvl = round(player_level * npc["level"])
            lvl = max(lvl, npc.get("calc_min", 0) or 1)
            if npc.get("calc_max"):
                lvl = min(lvl, npc["calc_max"])
            return max(1, lvl)
        return int(npc.get("level", 1))

    def npc_attributes(self, npc, level):
        """Health/magicka/stamina of an auto-calc NPC: race base + the NPC's offset + (level-1) x per-level gain,
        where the gain is iAVDhmsLevelUp x (class weight / sum of weights) for each attribute, plus
        fNPCHealthLevelBonus for health.  Fitted to and checked against the game's DNAM totals."""
        race = self.d["race"][npc["race"]]
        cls = self.d["clas"].get(npc.get("class"), {})
        w = [cls.get("health_weight", 0), cls.get("magicka_weight", 0), cls.get("stamina_weight", 0)]
        tot = float(sum(w)) or 1.0
        up = self.g("iAVDhmsLevelUp")
        n = max(0, level - 1)
        return {"health": race["health"] + npc.get("health_offset", 0) + n * (up * w[0] / tot + self.g("fNPCHealthLevelBonus")),
                "magicka": race["magicka"] + npc.get("magicka_offset", 0) + n * up * w[1] / tot,
                "stamina": race["stamina"] + npc.get("stamina_offset", 0) + n * up * w[2] / tot}

    def npc_skills(self, npc, level):
        """Skill values of an auto-calc NPC: 15 + the race's boost + the NPC's offset + (level-1) x
        iAVDSkillsLevelUp x (class skill weight / sum of weights), rounded (capped at 100)."""
        race = self.d["race"][npc["race"]]
        cls = self.d["clas"].get(npc.get("class"), {})
        w = cls.get("skill_weights", {})
        tot = float(sum(w.values())) or 1.0
        boost = {SKILLS[av - 6]: b for av, b in race.get("skill_boosts", []) if 6 <= av <= 23}
        up = self.g("iAVDSkillsLevelUp")
        out = {}
        for s in SKILLS:
            v = 15 + boost.get(s, 0) + npc.get("skill_offsets", {}).get(s, 0) + max(0, level - 1) * up * w.get(s, 0) / tot
            out[s] = min(100, int(v + 0.5))
        return out

    def npc_stats(self, npc_id, player_level):
        """Everything the arena needs about an NPC at a player level."""
        npc, chain = self.resolve_npc(npc_id)
        lvl = self.npc_level(npc, player_level)
        race = self.d["race"][npc["race"]]
        return {"id": npc_id, "edid": self.d["npc_"][npc_id]["edid"], "level": lvl, "race": npc["race"],
                "race_edid": race.get("edid"), **self.npc_attributes(npc, lvl), "skills": self.npc_skills(npc, lvl),
                "unarmed_damage": race.get("unarmed_damage"), "unarmed_reach": race.get("unarmed_reach"),
                "size": race.get("size"), "combat_style": npc.get("combat_style"),
                "resist": self.actor_resistances(npc["race"], npc.get("spells", [])), "template_chain": chain}

    def verify_npc_stats(self):
        """Compare npc_attributes with the DNAM totals the game stored, over every fixed-level auto-calc NPC with
        no stats template.  Returns (checked, matched_health, matched_stamina, mismatches[:10])."""
        checked = mh = ms = 0
        bad = []
        for nid, n in self.d["npc_"].items():
            if not (n.get("flags", 0) & 0x10) or n.get("level_is_mult") or n.get("template_flags", 0) & 0x2:
                continue
            if "dnam_health" not in n or n.get("race") not in self.d["race"] or n.get("class") not in self.d["clas"]:
                continue
            a = self.npc_attributes(n, int(n["level"]))
            checked += 1
            okh = abs(a["health"] - n["dnam_health"]) <= 1
            oks = abs(a["stamina"] - n["dnam_stamina"]) <= 1
            mh += okh
            ms += oks
            if not (okh and oks) and len(bad) < 10:
                bad.append((nid, n["edid"], n["level"], a["health"], n["dnam_health"], a["stamina"], n["dnam_stamina"]))
        return checked, mh, ms, bad

    # --- items and actors as the arena sees them ----------------------------------------------------------------
    ITEM_TABLES = (("weap", "weapon"), ("armo", "armor"), ("ammo", "ammo"), ("alch", "potion"), ("spel", "spell"),
                   ("ench", "enchantment"), ("shou", "shout"), ("mgef", "effect"), ("proj", "projectile"),
                   ("perk", "perk"), ("otft", "outfit"), ("lvli", "item_list"), ("lvln", "actor_list"),
                   ("npc_", "actor"), ("race", "race"), ("clas", "class"), ("csty", "combat_style"))

    def item(self, form_id):
        """One record by runtime form id (8 hex digits, any case) with its kind and the features the brain compares:
        weapons (damage, speed, reach, stagger, weight, value, base dps = damage x speed, enchantment effects),
        armour (rating, slots, type, weight, enchantment), ammo, potions and spells (effects expanded with their
        magic effect's archetype, resisted actor value and school).  None if the id is unknown."""
        fid = form_id.upper() if isinstance(form_id, str) else f"{form_id:08X}"
        for table, kind in self.ITEM_TABLES:
            rec = self.d.get(table, {}).get(fid)
            if rec is not None:
                out = {"id": fid, "kind": kind, **rec}
                break
        else:
            return None
        if kind == "weapon":
            out["dps_base"] = out.get("damage", 0) * out.get("speed", 1.0)
            out["ranged"] = out.get("type") in ("bow", "crossbow")
        if kind == "armor":
            out["skill"] = {"light": "LightArmor", "heavy": "HeavyArmor"}.get(out.get("armor_type"), "")
        eid = out.get("enchant")
        if eid and eid in self.d["ench"]:
            out["enchant_effects"] = self._effects(self.d["ench"][eid].get("effects", []))
        if "effects" in out and kind in ("potion", "spell", "enchantment"):
            out["effects"] = self._effects(out["effects"])
        return out

    def _effects(self, effects):
        res = []
        for e in effects:
            m = self.d["mgef"].get(e["mgef"], {})
            res.append({**e, "edid": m.get("edid", ""), "archetype": m.get("archetype"), "av": m.get("av"),
                        "resist_av": m.get("resist_av"), "school_av": m.get("school_av"),
                        "hostile": "hostile" in m.get("flag_names", []), "projectile": m.get("projectile", "")})
        return res

    def _flatten(self, refs, level, rng, depth=0):
        """[(ref, count)] with levelled lists resolved at `level`."""
        out = []
        for ref, cnt in refs:
            if ref in self.d["lvli"] and depth < 6:
                out += self._flatten(self.resolve_list(ref, level, rng), level, rng, depth + 1)
            elif ref in self.d.get("otft", {}) and depth < 6:
                out += self._flatten([(x, 1) for x in self.d["otft"][ref]["items"]], level, rng, depth + 1)
            else:
                out.append((ref, cnt))
        return out

    ARMOR_SLOTS = 0x1 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x100 | 0x200 | 0x1000

    def resolve_gear(self, npc, player_level, rng=None):
        """What an NPC carries and wears: inventory (CNTO) plus its default outfit, levelled lists rolled at the
        player's level.  Worn armour = for each biped slot the highest-rated piece that overlaps nothing already
        worn; the primary weapon = the best melee weapon, or the best bow with ammo when the combat style scores
        ranged above melee (or there is no melee weapon).  `npc` is a resolved record (resolve_npc)."""
        rng = rng or self.rng
        refs = [(i, max(1, c)) for i, c in npc.get("items", [])]
        if npc.get("outfit"):
            refs.append((npc["outfit"], 1))
        flat = self._flatten(refs, player_level, rng)
        weapons, armors, ammo, potions = [], [], [], []
        for ref, cnt in flat:
            if ref in self.d["weap"]:
                weapons.append(ref)
            elif ref in self.d["armo"]:
                armors.append(ref)
            elif ref in self.d["ammo"]:
                ammo.append((ref, cnt))
            elif ref in self.d.get("alch", {}):
                potions.append((ref, cnt))
        worn, used = [], 0
        for ref in sorted(set(armors), key=lambda a: -self.d["armo"][a].get("rating", 0)):
            bf = self.d["armo"][ref].get("biped", 0) & self.ARMOR_SLOTS
            if bf and not used & bf:
                worn.append(ref)
                used |= bf
        melee = [w for w in set(weapons) if self.d["weap"][w].get("type") not in ("bow", "crossbow", "staff", "hand_to_hand")]
        bows = [w for w in set(weapons) if self.d["weap"][w].get("type") in ("bow", "crossbow")]
        staves = [w for w in set(weapons) if self.d["weap"][w].get("type") == "staff"]
        best = lambda ws: max(ws, key=lambda w: (self.d["weap"][w].get("damage", 0), w)) if ws else None
        cs = self.d["csty"].get(npc.get("combat_style"), {}).get("general", {})
        prefer_ranged = cs.get("score_ranged", 0) > cs.get("score_melee", 0)
        primary = best(bows) if bows and (prefer_ranged or not melee) else best(melee)
        return {"weapons": sorted(set(weapons)), "armor": sorted(set(armors)), "worn": worn, "primary": primary,
                "melee": best(melee), "bow": best(bows), "staff": best(staves),
                "shield": next((a for a in worn if self.d["armo"][a].get("biped", 0) & 0x200), None),
                "ammo": ammo, "potions": potions}

    def actor_at(self, actor_id, player_level, rng=None):
        """THE query for the arena: an actor as it appears when spawned for a player at `player_level`.
        `actor_id` is an NPC_ id, or a levelled character list (LVLN) which is rolled with `rng` first.
        Returns a dict:
          id, edid, spawn_list (the LVLN or None), level, race, race_edid, size, health, magicka, stamina, skills,
          resist {av: percent} (race and ability spells; 39 DamageResist, 40 poison, 41 fire, 42 shock, 43 frost,
          44 magic, 45 disease), unarmed_damage, unarmed_reach, combat_style (csty dict), ai (AIDT dict),
          spells [{id, edid, cost, cast, delivery, effects}], gear (resolve_gear), armor_rating (sum after the
          NPC's armour skill), armor_reduction (0..0.8), melee/ranged: {weapon id, damage (skill applied, NPC),
          speed, reach, stagger, stamina_power_attack} or None, perks (ids), template_chain."""
        rng = rng or self.rng
        spawn = None
        if actor_id in self.d["lvln"]:
            spawn = actor_id
            leaves = []
            for _ in range(8):
                leaves = [r for r, _c in self.resolve_list(actor_id, player_level, rng)]
                if leaves:
                    break
            if not leaves:
                return None
            actor_id = leaves[0]
        if actor_id not in self.d["npc_"]:
            return None
        npc, chain = self.resolve_npc(actor_id)
        st = self.npc_stats(actor_id, player_level)
        gear = self.resolve_gear(npc, player_level, rng)
        sk = st["skills"]
        ratings = []
        for a in gear["worn"]:
            rec = self.d["armo"][a]
            skill = sk.get({"light": "LightArmor", "heavy": "HeavyArmor"}.get(rec.get("armor_type"), ""), 0)
            ratings.append(self.armor_piece_rating(rec.get("rating", 0), skill, pc=False))
        spells = []
        for sid in npc.get("spells", []):
            sp = self.d["spel"].get(sid)
            if sp and sp.get("spell_type") == "spell":
                spells.append({"id": sid, "edid": sp["edid"], "cost": sp.get("cost"), "cast": sp.get("cast"),
                               "delivery": sp.get("delivery"), "effects": self._effects(sp["effects"])})

        def attack(wid):
            if not wid:
                return None
            w = self.d["weap"][wid]
            ammo_dmg = 0.0
            if w.get("type") in ("bow", "crossbow") and gear["ammo"]:
                ammo_dmg = max(self.d["ammo"][a].get("damage", 0) for a, _c in gear["ammo"])
            skill = sk.get(w.get("skill", ""), 0)
            base = w.get("damage", 0) + ammo_dmg
            return {"weapon": wid, "type": w.get("type"), "damage": self.weapon_damage(base, skill, pc=False),
                    "speed": w.get("speed"), "reach": w.get("reach"), "stagger": w.get("stagger"),
                    "stamina_power_attack": self.power_attack_stamina(w.get("weight", 0)), "ammo_damage": ammo_dmg}
        csty = self.d["csty"].get(npc.get("combat_style"), {})
        return {**{k: st[k] for k in ("id", "edid", "level", "race", "race_edid", "size", "health", "magicka",
                                       "stamina", "skills", "resist", "unarmed_damage", "unarmed_reach")},
                "spawn_list": spawn, "combat_style": csty, "combat_style_id": npc.get("combat_style"),
                "ai": npc.get("ai", {}), "spells": spells, "gear": gear, "armor_rating": sum(ratings),
                "armor_reduction": self.armor_reduction(ratings) if ratings else 0.0,
                "melee": attack(gear["melee"]), "ranged": attack(gear["bow"]),
                "perks": [p for p, _r in npc.get("perks", [])], "template_chain": chain}

    # --- levelled lists -------------------------------------------------------------------------------------
    def lvl_eligible(self, list_id, level, table=None):
        """The entries a levelled list can give at `level`: all with entry level <= level when the list's
        'calculate from all levels <= PC level' flag (0x1) is set, otherwise only those at the highest entry
        level <= level.  Returns (entries, chance_none)."""
        lst = (self.d["lvln"].get(list_id) if table != "lvli" else None) or self.d["lvli"].get(list_id)
        ents = [e for e in lst["entries"] if e["level"] <= level]
        if ents and not lst.get("flags", 0) & 0x1:
            top = max(e["level"] for e in ents)
            ents = [e for e in ents if e["level"] == top]
        return ents, lst.get("chance_none", 0)

    def resolve_list(self, list_id, level, rng=None, depth=0):
        """Resolve a levelled list (LVLN or LVLI) to [(form id, count)]: roll chance_none, pick one eligible entry,
        recurse into nested lists; flag 0x4 ('use all') returns every eligible entry; flag 0x2 ('for each item in
        count') rolls once per count."""
        rng = rng or self.rng
        lst = self.d["lvln"].get(list_id) or self.d["lvli"].get(list_id)
        if lst is None:
            return [(list_id, 1)]
        if depth > 8:
            return []
        if rng.random() * 100.0 < lst.get("chance_none", 0):
            return []
        ents, _ = self.lvl_eligible(list_id, level)
        if not ents:
            return []
        fl = lst.get("flags", 0)
        picks = ents if fl & 0x4 else [rng.choice(ents)]
        out = []
        for e in picks:
            reps = e["count"] if fl & 0x2 else 1
            for _ in range(max(1, reps)):
                sub = self.resolve_list(e["ref"], level, rng, depth + 1)
                if e["ref"] in self.d["lvln"] or e["ref"] in self.d["lvli"]:
                    out += [(r, c * (1 if fl & 0x2 else max(1, e["count"]))) for r, c in sub]
                else:
                    out.append((e["ref"], 1 if fl & 0x2 else max(1, e["count"])))
        return out

    def leaf_npcs(self, list_id, level, depth=0):
        """Every NPC_ id a levelled character list can give at a level (deterministic, for tables and tests)."""
        if list_id in self.d["npc_"] and list_id not in self.d["lvln"]:
            return [list_id]
        if depth > 8 or list_id not in self.d["lvln"]:
            return []
        out = []
        for e in self.lvl_eligible(list_id, level)[0]:
            for x in self.leaf_npcs(e["ref"], level, depth + 1):
                if x not in out:
                    out.append(x)
        return out
