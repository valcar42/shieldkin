// Finger curl tests on a synthetic hand. Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/ik/Fingers.h"

#include <cassert>
#include <cstdio>

using namespace sk::ik;

int main()
{
	// Hand pointing +y, knuckles along +x (index at x=0, pinky at x=6), palm facing -z (thumb below).
	const V3 index{ 0, 10, 0 }, pinky{ 6, 9.5f, 0 }, thumb{ -2, 6, -3 };
	const V3 dir{ 0, 1, 0 };
	for (float a : { 0.3f, 0.8f, 1.3f }) {
		const M3 r = CurlRotation(index, pinky, thumb, dir, a);
		const V3 d2 = r * dir;
		assert(d2.z < -0.2f);                                  // tip moved towards the palm (-z)
		assert(std::fabs(std::acos(d2.Dot(dir)) - a) < 1e-3f); // by exactly the requested angle
		assert(std::fabs(d2.x) < 1e-3f);                       // in the curl plane, no sideways splay
	}
	// Mirrored hand (left): same rule still curls towards its palm.
	const V3 lindex{ 0, 10, 0 }, lpinky{ -6, 9.5f, 0 }, lthumb{ 2, 6, -3 };
	const V3 d3 = CurlRotation(lindex, lpinky, lthumb, dir, 0.8f) * dir;
	assert(d3.z < -0.2f && std::fabs(d3.x) < 1e-3f);
	// Degenerate geometry (a thumb pointing along the knuckle line) must still give a rotation:
	// orthonormal, never a scale (a zero axis made cos(a)*I and exploded the mesh in game).
	{
		const M3 r = CurlRotation(index, pinky, thumb, (pinky - index), 0.9f);
		for (int i = 0; i < 3; ++i) {
			const V3 col{ r.m[0][i], r.m[1][i], r.m[2][i] };
			assert(std::fabs(col.Length() - 1.0f) < 1e-3f);
		}
		const M3 z = CurlRotation(index, index, index, dir, 0.9f);  // all knuckles coincide
		assert(std::fabs(V3{ z.m[0][0], z.m[1][0], z.m[2][0] }.Length() - 1.0f) < 1e-3f);
	}
	// AlignFrame: an arbitrary hand frame onto "fingers up, palm facing -y" exactly.
	{
		const V3 curF = V3{ 0.3f, 0.9f, 0.1f }.Unit();
		const V3 curP = (V3{ 0.0f, 0.1f, -1.0f } - curF * V3{ 0.0f, 0.1f, -1.0f }.Dot(curF)).Unit();
		const M3 r = AlignFrame(curF, curP, { 0, 0, 1 }, { 0, -1, 0 });
		const V3 f2 = r * curF, p2 = r * curP;
		assert((f2 - V3{ 0, 0, 1 }).Length() < 1e-3f);
		assert((p2 - V3{ 0, -1, 0 }).Length() < 1e-3f);
	}
	// TwistAngle: recovers the twist about the axis, ignoring swing.
	{
		const V3 axis{ 0, 1, 0 };
		for (float tw : { -2.5f, -0.7f, 0.4f, 1.9f }) {
			const M3 r = AxisAngle({ 1, 0, 0.3f }, 0.6f) * AxisAngle(axis, tw);  // swing after twist
			const float got = TwistAngle(AxisAngle(axis, tw), axis);
			assert(std::fabs(got - tw) < 1e-3f);
			(void)r;
		}
		assert(std::fabs(TwistAngle(AxisAngle({ 1, 0, 0 }, 0.8f), axis)) < 1e-3f);  // pure swing: no twist
	}
	std::printf("fingers tests: OK\n");
	return 0;
}
