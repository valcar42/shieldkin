#pragma once

#include <string>

// The Gym Gallery's recorder, client side (docs/design/interaction-gym.md, "Recording"; tools/linux/gym/recorder.py reads it).
// A dev command through the console bridge (so only in a dev build with [Dev] RemoteConsole=1; nothing runs until it is sent):
//
//   !trace on [radius]   start: truncate Data/SKSE/Plugins/ShieldKin-trace[-<name>].jsonl and write, 10 times a second, what is
//                        loaded within radius (default 3000 units, 500..8000) of the player
//   !trace on [radius] cam  the same, and every frame also carries "c", "w", "pk" below (a capture run only: tools/linux/gym/capture.py)
//   !trace off           stop (also stops by itself at 64 MB)
//   !trace               log the state
//
// Lines (JSON, one per line; ids hex, positions in game units, angles in radians clockwise from +y):
//   {"k":"hdr","t":ms,"cell":"..","world":"..","r":radius,"objs":[{"id","base","type","x","y","z","rz","b":[minx,miny,minz,maxx,maxy,maxz]}]}
//        on start and on every cell change: the doors, activators, containers, furniture, movable statics, hazards and loose items
//        in range, with their bounds (the reference's own GetBoundMin/Max). These are the candidates for "movers".
//   {"k":"f","t":ms,"p":[x,y,z,yaw,flags],"a":[[id,base,x,y,z,yaw,flags],...],"m":[[id,x,y,z,rz,state],...]}
//        a frame: the player; the actors in range (high process, at most 64); the candidates that moved, turned, opened or closed,
//        or were enabled or disabled since they were last written (at most 128 looked at per frame, round robin).
//        with cam: "c":[x,y,z, 9 floats: the head node's world rotation, its columns 0,1,2]; "w":[hand (0 left, 1 right),x,y,z,dx,dy,dz], the using hand's pick ray;
//        "pk":[[id,name,dist,hx,hy,hz] for the left wand, the right wand, the HMD], CrosshairPickData as it stands (docs/re/INTERACTION.md).
//   actor flags: 1 dead, 2 in combat, 4 hostile to the player, 8 sneaking, 16 weapon drawn, 32 bleeding out (downed), 64 sitting, 128 a person (race ActorTypeNPC; else a creature)
//   mover state: open state (0 none, 1 open, 2 opening, 3 closed, 4 closing) + 8 if disabled
// The work per frame is bounded (actors <= 64, candidates <= 128 checked, the header <= 1500 objects); handles, never raw pointers,
// are kept between frames.
namespace shieldkin::trace
{
	bool Command(const std::string& a_cmd);  // the console bridge's "!trace ..." (true when it was one)
}
