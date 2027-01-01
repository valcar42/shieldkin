#pragma once

// How the loadout wheel is DRAWN (docs/design/loadouts.md section 3). Engine-free geometry, so tools/test/test_loadout_rules.py runs it headless;
// Loadouts.cpp feeds these numbers to Scaleform's drawing API (createEmptyMovieClip / beginFill / moveTo / lineTo / createTextField) on the HUD
// movie. Nothing here is an image: the ring segments are polygons, the text is the game's own font.
//
// Why Scaleform on the HUD movie and not geometry in the world: it is the engine's own 2D path (the pointer menus, the message boxes and the
// HUD already run on it in VR), it brings the game's font, localisation and text layout for free, and it needs no shader, vertex format or
// mesh creation that CommonLib gives no helper for. World geometry would need a mesh, a shader property, and a stroke font written for the
// text, all blind. The price is that the wheel lives on the HUD quad, not in the room: it is placed where the off-hand wrist appears in the
// view (ProjectToStage), so it sits over the wrist and always faces the head, but it does not have depth. The selection stays 3D (the fingertip
// against the wrist's plane, LoadoutWheel.h); the drawing only shows it.

#include <algorithm>
#include <cmath>
#include <string>
#include <vector>

namespace shieldkin::loadout_wheel
{
	struct Pt
	{
		float x{}, y{};
	};

	constexpr float kStageW = 1280.0f, kStageH = 720.0f;  // the HUD movie's stage (Skyrim's menus are authored at 1280 x 720)

	struct Look
	{
		float inner{ 62.0f }, outer{ 175.0f };  // ring radii, stage pixels (about 14% of the stage height across: readable at arm's length)
		float gapDeg{ 2.5f };                    // the gap between segments
		float stepDeg{ 6.0f };                   // arc resolution
		float textRadius{ 118.0f };
		float textW{ 118.0f }, textH{ 60.0f };
		int   nameChars{ 14 }, weaponChars{ 16 };
	};

	// Colours (0xRRGGBB) and alphas (0..100): the segments dark glass, the highlighted one bright.
	constexpr unsigned kFill = 0x1B2A3A, kFillHi = 0x4DA3FF, kLine = 0xBFD8F2, kLineHi = 0xFFFFFF, kText = 0xDCE8F5, kTextHi = 0xFFFFFF, kCentre = 0x0E1620;
	constexpr float    kFillAlpha = 72, kFillHiAlpha = 94;

	// The polygon of segment i of count, around (0,0), segment 0 centred at 12 o'clock, clockwise, y down (stage coordinates).
	inline std::vector<Pt> Wedge(int i, int count, const Look& l = {})
	{
		std::vector<Pt> p;
		if (count <= 0) {
			return p;
		}
		const float seg = 360.0f / static_cast<float>(count);
		const float gap = count > 1 ? l.gapDeg : 0.0f;
		const float a0 = seg * static_cast<float>(i) - seg / 2 + gap / 2, a1 = seg * static_cast<float>(i) + seg / 2 - gap / 2;
		const int   n = (std::max)(1, static_cast<int>(std::ceil((a1 - a0) / l.stepDeg)));
		auto        at = [&](float deg, float r) {
            const float a = deg * 3.14159265f / 180.0f;
            return Pt{ std::sin(a) * r, -std::cos(a) * r };
		};
		for (int k = 0; k <= n; ++k) {
			p.push_back(at(a0 + (a1 - a0) * static_cast<float>(k) / static_cast<float>(n), l.outer));
		}
		for (int k = n; k >= 0; --k) {
			p.push_back(at(a0 + (a1 - a0) * static_cast<float>(k) / static_cast<float>(n), l.inner));
		}
		return p;
	}

	// Where segment i's text sits (its top-left corner), around (0,0).
	inline Pt LabelBox(int i, int count, const Look& l = {})
	{
		const float a = 2 * 3.14159265f * static_cast<float>(i) / static_cast<float>(count);
		return { std::sin(a) * l.textRadius - l.textW / 2, -std::cos(a) * l.textRadius - l.textH / 2 };
	}

	inline std::string Trunc(const std::string& s, int n)
	{
		if (static_cast<int>(s.size()) <= n) {
			return s;
		}
		return s.substr(0, static_cast<std::size_t>((std::max)(1, n - 1))) + "~";
	}

	// The segment's text: its name, then its main weapon.
	inline std::string SegmentText(const std::string& name, const std::string& weapon, const Look& l = {})
	{
		return Trunc(name, l.nameChars) + "\n" + Trunc(weapon, l.weaponChars);
	}

	// The centre label: the highlighted loadout and what to do, or the way out.
	inline std::string CentreText(int highlight, const std::vector<std::string>& names, const Look& l = {})
	{
		if (highlight >= 0 && highlight < static_cast<int>(names.size())) {
			return Trunc(names[static_cast<std::size_t>(highlight)], l.nameChars) + "\nTrigger: swap";
		}
		return "Point at a\nloadout\n(Grip: cancel)";
	}

	// Where the wheel's centre goes on the HUD stage so it sits over the wrist as the head sees it. yaw / pitch: the direction of the wrist from the
	// headset, in the headset's own frame (degrees, right and up positive). fovH: how wide the HUD quad looks from the head (degrees), a tunable
	// the first headset session calibrates (`wheel.hudFovH`). The wheel is kept wholly on the stage.
	inline Pt ProjectToStage(float yawDeg, float pitchDeg, float fovHDeg, const Look& l = {})
	{
		const float rad = 3.14159265f / 180.0f;
		const float half = std::tan(std::clamp(fovHDeg, 20.0f, 150.0f) * rad / 2);
		const float halfV = half * kStageH / kStageW;
		const float x = kStageW / 2 + std::tan(std::clamp(yawDeg, -85.0f, 85.0f) * rad) / half * (kStageW / 2);
		const float y = kStageH / 2 - std::tan(std::clamp(pitchDeg, -85.0f, 85.0f) * rad) / halfV * (kStageH / 2);
		const float m = l.outer + 12.0f;
		return { std::clamp(x, m, kStageW - m), std::clamp(y, m, kStageH - m) };
	}
}
