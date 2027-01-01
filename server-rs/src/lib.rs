//! Shared by the server and the rendezvous: safe wrappers over the C++ protocol (net/c/sknet_c.h).
pub mod journal;
pub mod retell;
pub mod restorefacts; // (r1102) a restore tells every game what the server holds
pub mod adopted;
pub mod net;
pub mod present;
pub mod looks; // (r921) where a server-run NPC looks and when its body turns: the server's choice, ShieldKin.Show kind 7
pub mod arbitration;
pub mod bodyloot;
pub mod claim;
pub mod clock;
pub mod coop;
pub mod desync;
pub mod dialogueaudit;
pub mod dialoguelab;
pub mod groundbuilds;
pub mod groundways;
pub mod gymfixture;
pub mod divergence;
pub mod ownership;
pub mod runclock;
pub mod tickclock;
pub mod oldworld;
pub mod outbox;
pub mod pause;
pub mod questitems;
pub mod radiant; // (r1024)
pub mod racks;
pub mod questsover; // (r1030)
pub mod queststop;
pub mod dm;
pub mod duels;
pub mod econ;
pub mod facts;
pub mod crime;
pub mod detect;
pub mod pickpocket;
pub mod theft;
pub mod trespass;
pub mod fightdoors;
pub mod fightjoins;
pub mod fights;
pub mod createdcalls;
pub mod createdfoes;
pub mod serverfoes;
pub mod setpiece;
pub mod servermade;
pub mod serverplace; // (r1075: where the server has a character, before anything else)
pub mod stampplace; // (r1086: a batch's places are its stamp's own instant's)
pub mod walkbody; // (bench irileth-walk-end: a story walk whose body a region has ends where that body arrives)
pub mod foecount;
pub mod foeshadow;
pub mod doorpress;
pub mod doorway;
pub mod interiors;
pub mod airfight;
pub mod flyers;
pub mod coming;
pub mod flystate;
pub mod forcegreet;
pub mod barks; // (r899)
pub mod hello;
pub mod errands;
pub mod execution;
pub mod blows;
pub mod inventories;
pub mod killmoves;
pub mod gifts;
pub mod grants;
pub mod gamedata;
pub mod grudges;
pub mod hits;
pub mod leveledpick;
pub mod loadout;
pub mod loot;
pub use sk_papyrus as papyrus; // the runtime lives in its own crate (sk-papyrus) so the model gym runs the same code
pub mod realm;
pub mod regiondoors;
pub mod regiongates;
pub mod relaytiers;
pub mod replay;
pub mod landspot;
pub mod gatesides;
pub mod partygate;
pub mod passcost;
pub mod respawnspot;
pub mod legreplay;
pub mod leaver; // (r1121) a player who changes space is told to those left behind
pub mod datacheck;
pub mod datafp;
pub mod proofinputs;
pub mod savefile;
pub mod savetruth;
pub mod seatdata;
pub mod seatmarkers;
pub mod simhost;
pub mod storyragdoll;
pub mod statepipe;
pub mod playeruse;
pub mod ownevents;
pub mod ownuse;
pub mod norun;
pub mod madestand; // (r1087) the driver of a body the server made to stand
pub mod corpses; // (r1098) where a dead placed character lies: the server's word
pub mod objtargets;
pub mod schedule;
pub mod catalog_extra;
pub mod streamnpcs;
pub mod story;
pub mod puzzles;
pub mod strikes;
pub mod summons;
pub mod storyact;
pub mod storyauth;
pub mod stageshown; // (r1063) a stage a game shows that the story has not reached: a DESYNC
pub mod strict;
pub mod storystrict;
pub mod storytrig;
pub mod storydoors;
pub mod enablechildren;
pub mod enablefacts;
pub mod storyfacts;
pub mod scenestream;
pub mod storyactors;
pub mod storylog;
pub mod carts;
pub mod rideseats;
pub mod owncarts;
pub mod onewriter;
pub mod cellload;
pub mod talk;
pub mod travel;
pub mod unknownfoe;
pub mod voice;
pub mod phantoms;
pub mod playerin;
pub mod hostpuppet;
pub mod newgame;
pub mod npchealth;
pub mod playerlock;
pub mod playermove;
pub mod hands;
pub mod vote;
pub mod weather;
pub mod world;
pub mod worldstream;
