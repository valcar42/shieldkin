#pragma once
// Engine-free two-bone IK (upper arm + forearm) for replica arms. Pure maths so it is unit-tested
// in milliseconds (core/tests/ik_test.cpp); the game plugin only adapts engine bone transforms.
// Conventions: column vectors, R * v; world rotation of a child = parent world * local.

#include <algorithm>
#include <cmath>

namespace sk::ik
{
	struct V3
	{
		float x{}, y{}, z{};
		V3    operator+(const V3& o) const { return { x + o.x, y + o.y, z + o.z }; }
		V3    operator-(const V3& o) const { return { x - o.x, y - o.y, z - o.z }; }
		V3    operator*(float s) const { return { x * s, y * s, z * s }; }
		float Dot(const V3& o) const { return x * o.x + y * o.y + z * o.z; }
		V3    Cross(const V3& o) const { return { y * o.z - z * o.y, z * o.x - x * o.z, x * o.y - y * o.x }; }
		float Length() const { return std::sqrt(Dot(*this)); }
		V3    Unit() const
		{
			const float l = Length();
			return l > 1e-6f ? *this * (1.0f / l) : V3{};
		}
	};

	struct M3
	{
		float m[3][3]{ { 1, 0, 0 }, { 0, 1, 0 }, { 0, 0, 1 } };
		V3    operator*(const V3& v) const
		{
			return { m[0][0] * v.x + m[0][1] * v.y + m[0][2] * v.z, m[1][0] * v.x + m[1][1] * v.y + m[1][2] * v.z,
				m[2][0] * v.x + m[2][1] * v.y + m[2][2] * v.z };
		}
		M3 operator*(const M3& o) const
		{
			M3 r;
			for (int i = 0; i < 3; ++i) {
				for (int j = 0; j < 3; ++j) {
					r.m[i][j] = m[i][0] * o.m[0][j] + m[i][1] * o.m[1][j] + m[i][2] * o.m[2][j];
				}
			}
			return r;
		}
		M3 Transpose() const
		{
			M3 r;
			for (int i = 0; i < 3; ++i) {
				for (int j = 0; j < 3; ++j) {
					r.m[i][j] = m[j][i];
				}
			}
			return r;
		}
	};

	// Rotation taking direction a onto direction b (Rodrigues). Identity if either is degenerate.
	inline M3 RotationBetween(V3 a, V3 b)
	{
		M3 r;
		a = a.Unit();
		b = b.Unit();
		V3          k = a.Cross(b);
		const float s = k.Length();
		const float c = std::clamp(a.Dot(b), -1.0f, 1.0f);
		if (s < 1e-6f || a.Length() == 0.0f || b.Length() == 0.0f) {
			return r;
		}
		k = k * (1.0f / s);
		const float t = 1.0f - c;
		r.m[0][0] = c + k.x * k.x * t;
		r.m[0][1] = k.x * k.y * t - k.z * s;
		r.m[0][2] = k.x * k.z * t + k.y * s;
		r.m[1][0] = k.y * k.x * t + k.z * s;
		r.m[1][1] = c + k.y * k.y * t;
		r.m[1][2] = k.y * k.z * t - k.x * s;
		r.m[2][0] = k.z * k.x * t - k.y * s;
		r.m[2][1] = k.z * k.y * t + k.x * s;
		r.m[2][2] = c + k.z * k.z * t;
		return r;
	}

	struct Solution
	{
		M3 upper;   // world-space rotation to apply to the upper arm (about the shoulder)
		M3 fore;    // then to the forearm (about the elbow, after the upper rotation)
		V3 elbow;   // solved elbow position
		V3 reach;   // where the hand ends up (target, clamped to reach)
		bool ok{ false };
	};

	// s/e/h: current shoulder, elbow, hand positions; target: desired hand; pole: preferred bend
	// direction for the elbow (world). Bone lengths come from the current pose and are preserved.
	inline Solution SolveTwoBone(const V3& s, const V3& e, const V3& h, const V3& target, const V3& pole)
	{
		Solution    out;
		const float l1 = (e - s).Length(), l2 = (h - e).Length();
		V3          d = target - s;
		float       dist = d.Length();
		if (l1 < 1e-3f || l2 < 1e-3f || dist < 1e-4f) {
			return out;
		}
		d = d * (1.0f / dist);
		dist = std::clamp(dist, std::fabs(l1 - l2) + 1e-3f * (l1 + l2), (l1 + l2) * 0.999f);  // reachable
		const float cosA = std::clamp((l1 * l1 + dist * dist - l2 * l2) / (2.0f * l1 * dist), -1.0f, 1.0f);
		V3          p = pole - d * pole.Dot(d);  // pole projected perpendicular to the reach line
		if (p.Length() < 1e-4f) {
			p = std::fabs(d.z) < 0.9f ? V3{ 0, 0, -1 } - d * (-d.z) : V3{ 1, 0, 0 } - d * d.x;
		}
		p = p.Unit();
		out.elbow = s + d * (l1 * cosA) + p * (l1 * std::sqrt((std::max)(0.0f, 1.0f - cosA * cosA)));
		out.reach = s + d * dist;
		out.upper = RotationBetween(e - s, out.elbow - s);
		const V3 hAfterUpper = s + out.upper * (h - s);  // hand position after the upper-arm rotation
		out.fore = RotationBetween(hAfterUpper - out.elbow, out.reach - out.elbow);
		out.ok = true;
		return out;
	}
}
