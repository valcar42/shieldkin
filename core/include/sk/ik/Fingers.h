#pragma once
// Engine-free finger curling: the bend axis comes from the hand's own geometry (the knuckle line,
// index base -> pinky base), and the direction is whichever moves the fingertip towards the palm
// (the side the thumb is on). No guessing a skeleton's local axis convention.

#include "sk/ik/TwoBone.h"

namespace sk::ik
{
	// Rotation taking a frame (finger direction a_curF, palm normal a_curP) onto a target frame
	// (a_wantF, a_wantP): first align the finger direction, then turn about it to align the palm.
	inline M3 AlignFrame(const V3& a_curF, const V3& a_curP, const V3& a_wantF, const V3& a_wantP)
	{
		const M3 r1 = RotationBetween(a_curF, a_wantF);
		const V3 f = a_wantF.Unit();
		V3       p1 = r1 * a_curP;
		p1 = p1 - f * p1.Dot(f);
		V3 wp = a_wantP - f * a_wantP.Dot(f);
		if (p1.Length() < 1e-5f || wp.Length() < 1e-5f) {
			return r1;
		}
		// Twist about f from p1 to wp (both perpendicular to f).
		const V3    a = p1.Unit(), b = wp.Unit();
		const float c = std::clamp(a.Dot(b), -1.0f, 1.0f), s = a.Cross(b).Dot(f);
		const float t = 1.0f - c;
		M3          r2;
		r2.m[0][0] = c + f.x * f.x * t;       r2.m[0][1] = f.x * f.y * t - f.z * s; r2.m[0][2] = f.x * f.z * t + f.y * s;
		r2.m[1][0] = f.y * f.x * t + f.z * s; r2.m[1][1] = c + f.y * f.y * t;       r2.m[1][2] = f.y * f.z * t - f.x * s;
		r2.m[2][0] = f.z * f.x * t - f.y * s; r2.m[2][1] = f.z * f.y * t + f.x * s; r2.m[2][2] = c + f.z * f.z * t;
		return r2 * r1;
	}

	// Angle (radians, signed) of the twist part of rotation a_r about axis a_axis (swing-twist
	// decomposition). Used to spread wrist roll along the forearm twist bones.
	inline float TwistAngle(const M3& a_r, V3 a_axis)
	{
		a_axis = a_axis.Unit();
		// Quaternion from a rotation matrix (column-vector convention).
		const auto& m = a_r.m;
		float       w, x, y, z;
		const float tr = m[0][0] + m[1][1] + m[2][2];
		if (tr > 0.0f) {
			const float s = std::sqrt(tr + 1.0f) * 2.0f;
			w = 0.25f * s; x = (m[2][1] - m[1][2]) / s; y = (m[0][2] - m[2][0]) / s; z = (m[1][0] - m[0][1]) / s;
		} else if (m[0][0] > m[1][1] && m[0][0] > m[2][2]) {
			const float s = std::sqrt(1.0f + m[0][0] - m[1][1] - m[2][2]) * 2.0f;
			w = (m[2][1] - m[1][2]) / s; x = 0.25f * s; y = (m[0][1] + m[1][0]) / s; z = (m[0][2] + m[2][0]) / s;
		} else if (m[1][1] > m[2][2]) {
			const float s = std::sqrt(1.0f + m[1][1] - m[0][0] - m[2][2]) * 2.0f;
			w = (m[0][2] - m[2][0]) / s; x = (m[0][1] + m[1][0]) / s; y = 0.25f * s; z = (m[1][2] + m[2][1]) / s;
		} else {
			const float s = std::sqrt(1.0f + m[2][2] - m[0][0] - m[1][1]) * 2.0f;
			w = (m[1][0] - m[0][1]) / s; x = (m[0][2] + m[2][0]) / s; y = (m[1][2] + m[2][1]) / s; z = 0.25f * s;
		}
		const float proj = x * a_axis.x + y * a_axis.y + z * a_axis.z;
		return std::remainder(2.0f * std::atan2(proj, w), 6.2831853f);  // q and -q are the same rotation
	}

	// Rotation about an axis (world), angle in radians.
	inline M3 AxisAngle(V3 a_axis, float a_angle)
	{
		if (a_axis.Length() < 1e-6f) {
			return M3{};  // never a scale
		}
		const V3    k = a_axis.Unit();
		const float c = std::cos(a_angle), s = std::sin(a_angle), t = 1.0f - c;
		M3          r;
		r.m[0][0] = c + k.x * k.x * t;       r.m[0][1] = k.x * k.y * t - k.z * s; r.m[0][2] = k.x * k.z * t + k.y * s;
		r.m[1][0] = k.y * k.x * t + k.z * s; r.m[1][1] = c + k.y * k.y * t;       r.m[1][2] = k.y * k.z * t - k.x * s;
		r.m[2][0] = k.z * k.x * t - k.y * s; r.m[2][1] = k.z * k.y * t + k.x * s; r.m[2][2] = c + k.z * k.z * t;
		return r;
	}

	// Rotation (world) that curls a finger joint by a_angle radians towards the palm.
	// a_indexBase/a_pinkyBase/a_thumbBase: knuckle positions; a_jointDir: the joint's direction
	// (joint -> next joint).
	inline M3 CurlRotation(const V3& a_indexBase, const V3& a_pinkyBase, const V3& a_thumbBase, const V3& a_jointDir, float a_angle)
	{
		const V3 d = a_jointDir.Unit();
		if (d.Length() < 0.5f) {
			return M3{};  // no direction: no curl (identity, never a scale)
		}
		V3 k = a_pinkyBase - a_indexBase;  // knuckle line ...
		k = k - d * k.Dot(d);              // ... made perpendicular to the finger (knuckles are staggered)
		V3 palm = a_thumbBase - a_indexBase;  // towards the palm side (thumb is palm-side of the knuckles)
		if (k.Length() < 1e-3f) {
			// Finger runs along the knuckle line (the thumb can): bend about the axis perpendicular
			// to the finger and the palm direction instead.
			k = d.Cross(palm - d * palm.Dot(d));
			if (k.Length() < 1e-3f) {
				return M3{};  // fully degenerate: leave the joint alone
			}
		}
		k = k.Unit();
		palm = palm - k * palm.Dot(k) - d * palm.Dot(d);  // perpendicular to knuckles and finger
		const V3 dirIfPositive = d * std::cos(a_angle) + k.Cross(d) * std::sin(a_angle);  // Rodrigues for d ⟂ k
		const float sign = dirIfPositive.Dot(palm) >= 0.0f ? 1.0f : -1.0f;
		// Axis-angle (k, sign*angle) as a matrix
		const float c = std::cos(sign * a_angle), s = std::sin(sign * a_angle), t = 1.0f - c;
		M3          r;
		r.m[0][0] = c + k.x * k.x * t;       r.m[0][1] = k.x * k.y * t - k.z * s; r.m[0][2] = k.x * k.z * t + k.y * s;
		r.m[1][0] = k.y * k.x * t + k.z * s; r.m[1][1] = c + k.y * k.y * t;       r.m[1][2] = k.y * k.z * t - k.x * s;
		r.m[2][0] = k.z * k.x * t - k.y * s; r.m[2][1] = k.z * k.y * t + k.x * s; r.m[2][2] = c + k.z * k.z * t;
		return r;
	}
}
