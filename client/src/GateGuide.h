#pragma once

// The party gate's guidance ([Experimental] GateGuide, default on; mq-run round 445, the owner's 7 Dec decision: "hold works, but you
// need to make it obvious what's expected of the players, e.g. where they need to be, and that they should be going there"). The server
// holds a trigger box that would lock a mate out until the whole party has entered it (server partygate.rs) and tells every game the same
// `gate` line (a stream: the latest wins, resent every 5 s while the hold lasts, once more when it ends). This header is the pure decision
// of what this player sees from that line and its own state: the parse, the role, the HUD line and the direction to the box. Std only,
// no engine types, so client/test/gate_guide_test.cpp runs it on any machine (tools/test/test_gate_guide.py). Flat and VR alike: the
// heading is the caller's (the head in VR, the body's facing off VR: Eyes.cpp's heading).

#include <charconv>
#include <cmath>
#include <cstdint>
#include <functional>
#include <map>
#include <optional>
#include <string>
#include <string_view>
#include <utility>
#include <vector>

namespace shieldkin::gateguide
{
	// No line heard for this long: the hold is gone (a server restart, a lost `end`): the notice clears by itself.
	inline constexpr double kStaleS = 12.0;
	// The HUD line is shown again this often while it lasts (Skyrim's HUD message fades after a few seconds; never every frame).
	inline constexpr double kShowEveryS = 5.0;
	// Skyrim units per metre (1 unit = 1.4287 cm).
	inline constexpr float kUnitsPerM = 70.0f;

	struct Gate
	{
		std::string                phase;  // begin | change | still | end
		std::uint32_t              volume{}, space{};
		float                      x{}, y{}, z{}, reach{};
		double                     left{};
		std::vector<std::uint16_t> entered, awaited, moved;
		// (round 475) every member's part from the server's `gaterole` line (sent right after each `gate` line): `in`, `last`, `moved`,
		// `awaited`, `stuck`. hasRoles false (an older server, or the line not heard yet): the role is inferred from the lists above.
		std::vector<std::pair<std::uint16_t, std::string>> roles;
		bool                                               hasRoles{};
		// (r487) the box's exact shape from the server's `gatebox` line (sent between `gate` and `gaterole`); hasBox false (an older
		// server, or the line not heard yet): the sphere of `reach` about the centre, as before.
		bool  hasBox{}, sphere{};
		float bx{}, by{}, bz{};      // its centre
		float hx{}, hy{}, hz{};      // half extents in its own frame (a sphere: radius hx)
		float rx{}, ry{}, rz{};      // the placed reference's rotation, radians (server sk-sim zones.rs `matrix`)
		float floor{};               // its lowest world z
	};

	// (r487) `gatebox`: `<phase> <box hex> <box|sphere> <cx> <cy> <cz> <hx> <hy> <hz> <rx> <ry> <rz> <floor z>` (server partygate.rs
	// `box_payload`); 13 words or more (a later server may add some: ignored).
	struct Box
	{
		std::string   phase;
		std::uint32_t volume{};
		bool          sphere{};
		float         v[10]{};  // cx cy cz hx hy hz rx ry rz floor
	};

	// `gaterole`: `<phase> <box hex> <id:role,...>` (server partygate.rs `roles_payload`; `-` = nobody).
	struct Roles
	{
		std::string                                        phase;
		std::uint32_t                                      volume{};
		std::vector<std::pair<std::uint16_t, std::string>> list;
	};

	namespace detail
	{
		inline std::vector<std::string_view> Words(std::string_view a_s)
		{
			std::vector<std::string_view> w;
			std::size_t                   i = 0;
			while (i < a_s.size()) {
				while (i < a_s.size() && a_s[i] == ' ') ++i;
				const auto b = i;
				while (i < a_s.size() && a_s[i] != ' ') ++i;
				if (i > b) w.push_back(a_s.substr(b, i - b));
			}
			return w;
		}
		inline bool Ids(std::string_view a_s, std::vector<std::uint16_t>& a_out)
		{
			if (a_s == "-") return true;
			std::size_t i = 0;
			while (i <= a_s.size()) {
				const auto j = (std::min)(a_s.find(',', i), a_s.size());
				unsigned   v = 0;
				const auto r = std::from_chars(a_s.data() + i, a_s.data() + j, v);
				if (r.ec != std::errc{} || r.ptr != a_s.data() + j || v > 0xFFFF) return false;
				a_out.push_back(static_cast<std::uint16_t>(v));
				i = j + 1;
			}
			return true;
		}
		inline bool Num(std::string_view a_s, double& a_v)
		{
			try {
				std::size_t n = 0;
				a_v = std::stod(std::string(a_s), &n);
				return n == a_s.size() && std::isfinite(a_v);
			} catch (...) {
				return false;
			}
		}
		inline bool Hex(std::string_view a_s, std::uint32_t& a_v)
		{
			const auto r = std::from_chars(a_s.data(), a_s.data() + a_s.size(), a_v, 16);
			return r.ec == std::errc{} && r.ptr == a_s.data() + a_s.size();
		}
		inline bool Has(const std::vector<std::uint16_t>& a_v, std::uint16_t a_id)
		{
			for (auto i : a_v)
				if (i == a_id) return true;
			return false;
		}
	}

	// `<phase> <box hex> <space hex> <x> <y> <z> <reach> <seconds left> <entered> <awaited> <moved>` (server partygate.rs `Notice`).
	inline std::optional<Gate> Parse(std::string_view a_payload)
	{
		const auto w = detail::Words(a_payload);
		if (w.size() != 11) return std::nullopt;
		Gate g;
		g.phase = std::string(w[0]);
		if (g.phase != "begin" && g.phase != "change" && g.phase != "still" && g.phase != "end") return std::nullopt;
		double v[5];
		if (!detail::Hex(w[1], g.volume) || !detail::Hex(w[2], g.space)) return std::nullopt;
		for (int i = 0; i < 5; ++i)
			if (!detail::Num(w[3 + i], v[i])) return std::nullopt;
		g.x = static_cast<float>(v[0]), g.y = static_cast<float>(v[1]), g.z = static_cast<float>(v[2]), g.reach = static_cast<float>(v[3]);
		g.left = (std::max)(0.0, v[4]);
		if (!detail::Ids(w[8], g.entered) || !detail::Ids(w[9], g.awaited) || !detail::Ids(w[10], g.moved)) return std::nullopt;
		return g;
	}

	// (round 475) the `gaterole` line; nullopt: not one we can read (logged by the caller, the hold's inference stands).
	inline std::optional<Roles> ParseRoles(std::string_view a_payload)
	{
		const auto w = detail::Words(a_payload);
		if (w.size() != 3) return std::nullopt;
		Roles r;
		r.phase = std::string(w[0]);
		if (r.phase != "begin" && r.phase != "change" && r.phase != "still" && r.phase != "end") return std::nullopt;
		if (!detail::Hex(w[1], r.volume)) return std::nullopt;
		if (w[2] == "-") return r;
		std::size_t i = 0;
		const auto  s = w[2];
		while (i <= s.size()) {
			const auto j = (std::min)(s.find(',', i), s.size());
			const auto item = s.substr(i, j - i);
			const auto c = item.find(':');
			if (c == std::string_view::npos) return std::nullopt;
			unsigned   v = 0;
			const auto res = std::from_chars(item.data(), item.data() + c, v);
			if (res.ec != std::errc{} || res.ptr != item.data() + c || v > 0xFFFF) return std::nullopt;
			const auto role = item.substr(c + 1);
			if (role != "in" && role != "last" && role != "moved" && role != "awaited" && role != "stuck") return std::nullopt;
			r.list.emplace_back(static_cast<std::uint16_t>(v), std::string(role));
			i = j + 1;
		}
		return r;
	}

	inline std::optional<Box> ParseBox(std::string_view a_payload)
	{
		const auto w = detail::Words(a_payload);
		if (w.size() < 13) return std::nullopt;
		Box b;
		b.phase = std::string(w[0]);
		if (b.phase != "begin" && b.phase != "change" && b.phase != "still" && b.phase != "end") return std::nullopt;
		if (!detail::Hex(w[1], b.volume)) return std::nullopt;
		if (w[2] != "box" && w[2] != "sphere") return std::nullopt;
		b.sphere = w[2] == "sphere";
		for (int i = 0; i < 10; ++i) {
			double d = 0.0;
			if (!detail::Num(w[3 + i], d)) return std::nullopt;
			b.v[i] = static_cast<float>(d);
		}
		if (b.v[3] <= 0.0f || (!b.sphere && (b.v[4] <= 0.0f || b.v[5] <= 0.0f))) return std::nullopt;
		return b;
	}

	// (r487) The box joins the hold it names (the same box); false: another box's.
	inline bool AttachBox(Gate& a_g, const Box& a_b)
	{
		if (a_b.volume != a_g.volume) return false;
		a_g.hasBox = true, a_g.sphere = a_b.sphere;
		a_g.bx = a_b.v[0], a_g.by = a_b.v[1], a_g.bz = a_b.v[2], a_g.hx = a_b.v[3], a_g.hy = a_b.v[4], a_g.hz = a_b.v[5];
		a_g.rx = a_b.v[6], a_g.ry = a_b.v[7], a_g.rz = a_b.v[8], a_g.floor = a_b.v[9];
		return true;
	}

	// The roles join the hold they name (the same box); false: another box's (the caller logs it and keeps the inference).
	inline bool Attach(Gate& a_g, const Roles& a_r)
	{
		if (a_r.volume != a_g.volume) return false;
		a_g.roles = a_r.list, a_g.hasRoles = true;
		return true;
	}

	inline std::string RoleOf(const Gate& a_g, std::uint16_t a_id)
	{
		for (const auto& [id, r] : a_g.roles)
			if (id == a_id) return r;
		return {};
	}

	enum class Role
	{
		kNone,     // not ours to show (no hold, or we are in neither list)
		kWaiting,  // we are in the box: "Waiting for <names> (N s)" (and who must walk in: stuck)
		kAwaited,  // the party waits for us: "The party is waiting for you: go <where>" and the countdown
		kClear,    // the hold is over: "Party gate cleared" (in, last) or "You were brought to your party" (moved)
		kStuck,    // (round 475) awaited, and the bound found no safe spot to bring us: walk in, no countdown
	};

	struct Me
	{
		std::uint16_t id{};
		std::uint32_t space{};
		float         x{}, y{}, z{};
		float         heading{};  // degrees, 0 = north (+Y), clockwise (Eyes.cpp's)
	};

	struct View
	{
		Role        role{ Role::kNone };
		std::string line;      // the HUD line ("" = none)
		bool        target{};  // a place to go: (tx, ty, tz) in our space (the eyes file's `gate`, the bots' goal)
		float       tx{}, ty{}, tz{};
		int         seconds{};
		bool        inside{};                // (round 475) InBox: within the server's sphere bound of the box (3D)
		int         climb{};                 // (round 475) the box is above (+1) or below (-1) us by more than its reach; 0: level
		std::vector<std::uint16_t> mates;    // (round 475) the waiting one's: every mate the party waits for (awaited and stuck)
		std::vector<std::uint16_t> stuck;    // (round 475) of those, the ones the bound cannot bring (they must walk in)
	};

	// "ahead", "to your left", "to your right", "behind you" from the bearing to the box relative to our heading.
	inline std::string Direction(const Me& a_me, float a_x, float a_y)
	{
		constexpr float kPi = 3.14159265f;
		const float     bearing = std::atan2(a_x - a_me.x, a_y - a_me.y) * 180.0f / kPi;  // 0 = north, clockwise
		float           rel = std::fmod(bearing - a_me.heading + 540.0f, 360.0f) - 180.0f;
		if (std::fabs(rel) <= 45.0f) return "ahead";
		if (std::fabs(rel) >= 135.0f) return "behind you";
		return rel < 0.0f ? "to your left" : "to your right";
	}

	inline std::string Names(const std::vector<std::uint16_t>& a_ids, const std::function<std::string(std::uint16_t)>& a_name)
	{
		std::string s;
		for (std::size_t i = 0; i < a_ids.size(); ++i) {
			s += (i == 0 ? "" : (i + 1 == a_ids.size() ? " and " : ", ")) + a_name(a_ids[i]);
		}
		return s;
	}

	// (r487) The games' inside test of the exact box (server partygate.rs `Shape::holds`, the same rule and constants; it agrees with
	// the server's own test, zones.rs `overlaps` with the human body's hull, except within 12 units of the shell): a point of the
	// body's axis (the feet, every kBodyStep up, and kBodyTop) in the box grown sideways by kGrow (each local axis by kGrow times its
	// horizontal share), in the box's frame; a sphere: within hx + kSphereGrow of its centre.
	inline constexpr float kBodyTop = 142.0f, kBodyStep = 10.0f, kGrow = 25.0f, kSphereGrow = 21.5f;

	// (r487) The hull's sideways reach at `a_k` over the feet (partygate.rs `reach`): a turned box tests the hull itself (tapered to a
	// point at 7 and 135, rings of 18 from 45 to 126, a 7-unit skin), an unturned one its bounding box (kGrow the whole height).
	inline float Reach(float a_k, bool a_turned)
	{
		if (!a_turned) return kGrow;
		const float r = a_k < 7.0f ? 0.0f : a_k < 45.0f ? 18.0f * (a_k - 7.0f) / 38.0f : a_k <= 126.0f ? 18.0f : a_k < 135.0f ? 18.0f * (135.0f - a_k) / 9.0f : 0.0f;
		return r + (kGrow - 18.0f);
	}

	// The box's axes in world coordinates: column i of Rx(-x) * Ry(-y) * Rz(-z) (zones.rs `matrix`), a[i] = axis i.
	inline void Axes(const Gate& a_g, float a_a[3][3])
	{
		const float sx = std::sin(a_g.rx), cx = std::cos(a_g.rx), sy = std::sin(a_g.ry), cy = std::cos(a_g.ry), sz = std::sin(a_g.rz), cz = std::cos(a_g.rz);
		const float m[3][3] = { { cy * cz, cy * sz, -sy }, { sx * sy * cz - cx * sz, sx * sy * sz + cx * cz, sx * cy }, { cx * sy * cz + sx * sz, cx * sy * sz - sx * cz, cx * cy } };
		for (int i = 0; i < 3; ++i)
			for (int j = 0; j < 3; ++j) a_a[i][j] = m[j][i];
	}

	// (r487) The box's point `a_p` in its own frame (local = M^T (p - c)).
	inline void Local(const Gate& a_g, float a_x, float a_y, float a_z, float a_out[3])
	{
		float a[3][3];
		Axes(a_g, a);
		const float d[3] = { a_x - a_g.bx, a_y - a_g.by, a_z - a_g.bz };
		for (int i = 0; i < 3; ++i) a_out[i] = a[i][0] * d[0] + a[i][1] * d[1] + a[i][2] * d[2];
	}

	inline bool InShape(const Gate& a_g, const Me& a_me)
	{
		float a[3][3], share[3];
		Axes(a_g, a);
		for (int i = 0; i < 3; ++i) share[i] = std::sqrt((std::max)(0.0f, 1.0f - a[i][2] * a[i][2]));
		const bool turned = a_g.rx != 0.0f || a_g.ry != 0.0f || a_g.rz != 0.0f;
		const int steps = static_cast<int>(kBodyTop / kBodyStep);
		for (int j = 0; j <= steps + 1; ++j) {
			const float k = (std::min)(static_cast<float>(j) * kBodyStep, kBodyTop);
			if (a_g.sphere) {
				// (the hull's core between 7 and 135: its disc at this height within the radius plus the convex radius)
				const float kc = (std::min)((std::max)(k, 7.0f), 135.0f);
				const float h = (std::max)(0.0f, std::hypot(a_me.x - a_g.bx, a_me.y - a_g.by) - (Reach(kc, true) - (kGrow - 18.0f)));
				const float dz = a_me.z + kc - a_g.bz;
				if (std::sqrt(h * h + dz * dz) <= a_g.hx + kSphereGrow - 18.0f) return true;
			} else {
				float l[3];
				Local(a_g, a_me.x, a_me.y, a_me.z + k, l);
				// (the excess past each face, within its axis's grow, and within kGrow together: the body's round footprint)
				const float h[3] = { a_g.hx, a_g.hy, a_g.hz };
				const float g = Reach(k, turned);
				float       e2 = 0.0f;
				bool        ok = true;
				for (int i = 0; i < 3; ++i) {
					const float e = (std::max)(0.0f, std::fabs(l[i]) - h[i]);
					ok = ok && e <= g * share[i], e2 += e * e;
				}
				if (ok && (!turned || e2 <= g * g)) return true;
			}
		}
		return false;
	}

	// (round 475) Inside the box. (r487) With its `gatebox`: the exact test above. Without (an older server): the server's first test
	// (storytrig.rs `inside_at`: the feet within `reach` of the centre in 3D), as before. Horizontal AND vertical: a player 8-9 m under
	// a high box (round 470, 000CD6AC: centre z 9000, reach 1174) is not inside.
	inline bool InBox(const Gate& a_g, const Me& a_me)
	{
		if (a_g.hasBox) return InShape(a_g, a_me);
		const float dx = a_g.x - a_me.x, dy = a_g.y - a_me.y, dz = a_g.z - a_me.z;
		return std::sqrt(dx * dx + dy * dy + dz * dz) <= a_g.reach;
	}

	// (r487) With its `gatebox`: the horizontal distance to the grown box's footprint (in its frame at our middle's height) and the
	// height to it: +1 our head is below its floor (the floor - our feet, "above you"), -1 our feet are above its top ("below you").
	inline float ShapeAhead(const Gate& a_g, const Me& a_me)
	{
		if (a_g.sphere) return (std::max)(0.0f, std::hypot(a_me.x - a_g.bx, a_me.y - a_g.by) - a_g.hx - kSphereGrow);
		float l[3];
		Local(a_g, a_me.x, a_me.y, a_me.z + 0.5f * kBodyTop, l);
		return std::hypot((std::max)(0.0f, std::fabs(l[0]) - a_g.hx - kGrow), (std::max)(0.0f, std::fabs(l[1]) - a_g.hy - kGrow));
	}

	// (round 475) Where the box is from us, for the text: "right here" only when InBox; else "N m <way>" to its edge (horizontal) and,
	// when the centre is above or below our feet by more than its reach (the vertical margin), "N m above you" / "N m below you" (to
	// its centre's height: the floor is not on the wire).
	inline std::string Where(const Gate& a_g, const Me& a_me, bool& a_inside, int& a_climb)
	{
		a_inside = InBox(a_g, a_me);
		float dz = a_g.z - a_me.z;
		float ahead = (std::max)(0.0f, std::hypot(a_g.x - a_me.x, a_g.y - a_me.y) - a_g.reach);
		a_climb = std::fabs(dz) > a_g.reach ? (dz > 0.0f ? 1 : -1) : 0;
		if (a_g.hasBox) {
			// (r487) to the box itself: its floor above our head, or its top below our feet (the top: the floor mirrored in the centre)
			const float up = a_g.floor - a_me.z, top = 2.0f * a_g.bz - a_g.floor, down = a_me.z - top;
			a_climb = up > kBodyTop ? 1 : down > 0.0f ? -1 : 0;
			dz = a_climb > 0 ? up : a_climb < 0 ? -down : 0.0f;
			ahead = ShapeAhead(a_g, a_me);
		}
		if (a_inside) return "right here";
		const int   hm = static_cast<int>(std::lround(ahead / kUnitsPerM));
		std::string s;
		if (hm > 2 || a_climb == 0) s = std::to_string((std::max)(hm, 1)) + " m " + Direction(a_me, a_g.x, a_g.y);
		if (a_climb != 0)
			s += (s.empty() ? "" : ", ") + std::to_string(std::lround(std::fabs(dz) / kUnitsPerM)) + " m " + (a_climb > 0 ? "above you" : "below you");
		return s;
	}

	// What we see `a_heardAgo` seconds after the last line `a_g` (nullopt: none heard). The countdown runs on from the line's.
	// `a_last`: the role we showed before (an end that no longer names us still clears what we showed: round 470 finding 3).
	// `a_hereByRole` (r832, [Experimental] GateHereByRole): see the awaited branch below.
	inline View Decide(const std::optional<Gate>& a_g, double a_heardAgo, const Me& a_me, const std::function<std::string(std::uint16_t)>& a_name,
		Role a_last = Role::kNone, bool a_hereByRole = false)
	{
		View v;
		if (!a_g) return v;
		const auto& g = *a_g;
		bool        in, awaited, stuck, moved;
		std::vector<std::uint16_t> wait, stuckIds;
		if (g.hasRoles) {
			const auto r = RoleOf(g, a_me.id);
			in = r == "in" || r == "last" || r == "moved", awaited = r == "awaited", stuck = r == "stuck", moved = r == "moved";
			for (const auto& [id, rr] : g.roles) {
				if (id == a_me.id) continue;
				if (rr == "awaited" || rr == "stuck") wait.push_back(id);
				if (rr == "stuck") stuckIds.push_back(id);
			}
		} else {
			in = detail::Has(g.entered, a_me.id), awaited = detail::Has(g.awaited, a_me.id), stuck = false, moved = detail::Has(g.moved, a_me.id);
			wait = g.awaited;
		}
		if (g.phase == "end" || a_heardAgo > kStaleS || a_heardAgo > g.left + kStaleS) {
			const bool shown = a_last == Role::kWaiting || a_last == Role::kAwaited || a_last == Role::kStuck;
			const bool ours = in || awaited || stuck || moved || detail::Has(g.moved, a_me.id) || shown;
			v.role = ours ? Role::kClear : Role::kNone;
			if (g.phase == "end" && ours) v.line = (moved || detail::Has(g.moved, a_me.id)) ? "You were brought to your party" : "Party gate cleared";
			return v;
		}
		v.seconds = static_cast<int>(std::ceil((std::max)(0.0, g.left - a_heardAgo)));
		if (awaited || stuck) {
			v.role = stuck ? Role::kStuck : Role::kAwaited;
			std::string where;
			if (g.space == a_me.space && g.space != 0) {
				v.target = true, v.tx = g.x, v.ty = g.y, v.tz = g.z;
				where = Where(g, a_me, v.inside, v.climb);
				if (a_hereByRole && v.inside) {
					// (r832, 12-17, GateHereByRole) the server is the only judge of who is in its box: while it says awaited (or stuck),
					// never "right here". Our InShape models the hull's rings as circles of 18; the engine's (the server's zones.rs
					// `overlaps`) are octagons, so at a turned box's face the two differ by up to 1.4 units. nav-helgen-party-gate,
					// batch-1218-0407/96c3c152: Freya stood 24.4 past 0010D966's face (turned 22.9 deg: InShape's limit 25, the
					// server's 23.7) and was told "right here" 8 showings in a row while the server still awaited her. The way in: a
					// step towards the box's middle.
					v.inside = false;
					where = "1 m " + Direction(a_me, g.hasBox ? g.bx : g.x, g.hasBox ? g.by : g.y);
				}
			}
			if (stuck) {
				v.seconds = 0;  // (no countdown: the bound could not bring us; the hold waits until we walk in)
				v.line = "No safe spot to bring you: walk to your party" + (where.empty() ? std::string() : ", " + where);
			} else {
				v.line = "The party is waiting for you: " + (where.empty() ? std::string("go to them") : v.inside ? where : "go " + where) +
				         ". You will be brought to them in " + std::to_string(v.seconds) + " s";
			}
		} else if (in && !wait.empty()) {
			v.role = Role::kWaiting;
			v.mates = wait, v.stuck = stuckIds;
			std::vector<std::uint16_t> coming;
			for (auto id : wait)
				if (!detail::Has(stuckIds, id)) coming.push_back(id);
			if (!coming.empty()) {
				v.line = "Waiting for " + Names(coming, a_name) + " (" + std::to_string(v.seconds) + " s)";
				if (!stuckIds.empty()) v.line += ". " + Names(stuckIds, a_name) + " must walk here: no safe spot";
			} else {
				v.seconds = 0;
				v.line = "Waiting for " + Names(stuckIds, a_name) + ": no safe spot, they must walk here";
			}
		}
		return v;
	}

	// Show the line now? A new role, or the last showing is `kShowEveryS` old (a persistent notice without spamming the HUD).
	inline bool ShouldShow(Role a_last, Role a_now, double a_sinceShown)
	{
		if (a_now == Role::kNone) return false;
		return a_now != a_last || (a_now != Role::kClear && a_sinceShown >= kShowEveryS);
	}

	// (r487, build 395 host DB8FB: "in another cell, never seen in this cell" for a mate a few metres away) Is a mate's body in our
	// area for its beam: the same cell, or, both cells exterior, the same worldspace (an exterior's cells are one open space; the cell
	// line between two players is invisible). An interior is its own cell only.
	inline bool SameArea(std::uint32_t a_cell, std::uint32_t a_myCell, bool a_ext, bool a_myExt, std::uint32_t a_ws, std::uint32_t a_myWs)
	{
		return a_cell == a_myCell || (a_ext && a_myExt && a_ws != 0 && a_ws == a_myWs);
	}

	// ---- (r487) every hold at once: the board ----
	// The server may hold several boxes for the party at once (different gates; builds 395/396 also held boxes of ONE gate apart, which
	// the server now merges). One slot per box: each `gate` line updates its box's slot and each `gaterole` its roles, every slot is
	// decided on its own (its own last role), and the screen shows the most urgent (awaited > stuck > waiting > cleared; a tie: the
	// newest hold). A box that takes the screen is shown at once (round 475's single slot kept the role, so a second box's "go there"
	// was never written: Bjorn D9620, host FBC39, Freya E151B).
	inline int Urgency(Role a_r)
	{
		return a_r == Role::kAwaited ? 4 : a_r == Role::kStuck ? 3 : a_r == Role::kWaiting ? 2 : a_r == Role::kClear ? 1 : 0;
	}

	struct Slot
	{
		std::optional<Gate>  gate;   // the last `gate` line of this box (none yet: only its roles were heard)
		std::optional<Roles> roles;  // its last `gaterole`
		std::optional<Box>   box;    // (r487) its last `gatebox`
		double               heard{}, shown{ -1e9 };
		Role                 role{ Role::kNone };
		std::uint64_t        order{};
	};

	struct Shown
	{
		std::optional<Gate> gate;    // the hold on the screen (its roles attached); none: nothing to show
		View                view;
		bool                show{};  // write its line now (a new box on the screen, a new role, or kShowEveryS since)
	};

	class Board
	{
	public:
		void Hear(Gate a_g, double a_now)
		{
			auto& s = At(a_g.volume);
			if (a_g.phase == "begin" && s.gate && s.gate->phase == "end") s.roles.reset(), s.box.reset();  // (an ended hold's never join a later one)
			s.gate = std::move(a_g), s.heard = a_now;
		}
		void HearRoles(Roles a_r) { At(a_r.volume).roles = std::move(a_r); }
		void HearBox(Box a_b) { At(a_b.volume).box = std::move(a_b); }
		bool Empty() const { return m_slots.empty(); }
		std::uint32_t Screen() const { return m_screen; }

		// Decide every hold, pick the one for the screen, and forget the holds that are over (cleared or gone).
		Shown Step(double a_now, const Me& a_me, const std::function<std::string(std::uint16_t)>& a_name, bool a_hereByRole = false)
		{
			Shown         out;
			std::uint32_t best = 0;
			int           bestU = -1;
			std::uint64_t bestO = 0;
			std::vector<std::pair<std::uint32_t, View>> views;
			for (auto& [vol, s] : m_slots) {
				if (!s.gate) continue;
				auto g = Merged(s);
				auto v = Decide(g, a_now - s.heard, a_me, a_name, s.role, a_hereByRole);
				const int u = Urgency(v.role);
				if (u > 0 && (u > bestU || (u == bestU && s.order > bestO))) best = vol, bestU = u, bestO = s.order;
				views.emplace_back(vol, std::move(v));
			}
			for (auto& [vol, v] : views) {
				auto& s = m_slots[vol];
				if (vol == best) {
					const bool took = best != m_screen;
					out.show = (took && v.role != Role::kNone) || ShouldShow(s.role, v.role, a_now - s.shown);
					if (out.show) s.shown = a_now;
					out.gate = Merged(s), out.view = v;
				}
				s.role = v.role;
			}
			m_screen = best;
			for (auto it = m_slots.begin(); it != m_slots.end();) {
				const bool over = it->second.gate && (it->second.role == Role::kClear || it->second.role == Role::kNone);
				it = over ? m_slots.erase(it) : std::next(it);
			}
			return out;
		}

	private:
		Slot& At(std::uint32_t a_v)
		{
			auto it = m_slots.find(a_v);
			if (it == m_slots.end()) it = m_slots.emplace(a_v, Slot{}).first, it->second.order = ++m_seq;
			return it->second;
		}
		static Gate Merged(const Slot& a_s)
		{
			Gate g = *a_s.gate;
			if (a_s.roles) Attach(g, *a_s.roles);
			if (a_s.box) AttachBox(g, *a_s.box);
			return g;
		}
		std::map<std::uint32_t, Slot> m_slots;
		std::uint64_t                 m_seq{};
		std::uint32_t                 m_screen{};
	};

	// ---- the marker ([Experimental] GateMarker, default on; mq-run round 448, the same 7 Dec decision: "where they need to be") ----
	// A beam of light standing in the world where the party waits: on the box's centre for the awaited player (the same place as the
	// text's "N m ahead" and the bots' goal: View's target), on each awaited mate for those inside (who is coming, from where). It is
	// the engine's own temporary effect (BSTempEffectParticle: a model in the cell's 3D; no reference, no form, not the player's map
	// marker), local presentation of the server's line only. Each beam is spawned with a short life (kMarkLifeS) and renewed while it is
	// wanted, so every way a hold can end for this game (the `end`, a lost line, a disconnect, the gate off, death, a cell change, a load,
	// a save) takes it down: at once where the client sees the exit (Plan's kExpire), within kMarkLifeS by itself where it cannot.
	inline constexpr double kMarkLifeS = 3.0;
	inline constexpr double kMarkRenewS = 1.0;
	// A mate's beam is placed again once the mate has walked this far from it (Skyrim units; ~4 m).
	inline constexpr float kMateFollow = 300.0f;
	// A vanilla model (Dawnguard ships inside Skyrim VR and Special Edition alike; the path is under Data/Meshes): the wayshrine's beam
	// of light, a column seen from afar. Listed in Skyrim VR's "Skyrim - Meshes0/1.bsa" directory (round 448).
	inline constexpr const char* kBeamModel = "DLC01\\Effects\\DLC1WayshrineLightBeam01.nif";
	inline constexpr float       kBoxScale = 1.0f, kMateScale = 0.5f;

	enum class On
	{
		kBox,   // the box's centre (the awaited player's goal)
		kMate,  // an awaited mate (seen from inside the box)
	};

	struct Mark
	{
		On            on{ On::kBox };
		std::uint16_t mate{};
		float         x{}, y{}, z{};
	};

	// The beams this player should see now: the same line and the same decision (Decide's View) as the HUD text, so the two agree.
	// `a_down`: a downed player sees none (the party raises them first; the text stays).
	inline std::vector<Mark> Marks(const std::optional<Gate>& a_g, const View& a_v, bool a_down)
	{
		std::vector<Mark> out;
		if (!a_g || a_down) return out;
		if ((a_v.role == Role::kAwaited || a_v.role == Role::kStuck) && a_v.target) {
			out.push_back({ On::kBox, 0, a_v.tx, a_v.ty, a_v.tz });
		} else if (a_v.role == Role::kWaiting) {
			for (auto id : a_v.mates) out.push_back({ On::kMate, id, 0.0f, 0.0f, 0.0f });  // (where: the caller's, from the mate's body)
		}
		return out;
	}

	// A beam this game holds: its mark, its anchor (the cell it was spawned in, or the mate's body; 0 = none), seconds since it was spawned
	// or renewed, and whether the engine still has it (its life not run out, its 3D still in the scene).
	struct Held
	{
		Mark          mark;
		std::uint64_t anchor{};
		double        age{};
		bool          alive{ true };
	};
	struct Want
	{
		Mark          mark;
		std::uint64_t anchor{};
	};
	enum class Act
	{
		kSpawn,   // a new beam for `mark`
		kRenew,   // `held` lives on: its life starts again
		kExpire,  // `held` goes now
	};
	struct Step
	{
		Act         act{};
		std::size_t held{};  // the held beam's index (a spawn: the want's)
		Mark        mark;
	};

	namespace detail
	{
		inline bool Same(const Mark& a, const Mark& b)
		{
			if (a.on != b.on || a.mate != b.mate) return false;
			const float tol = a.on == On::kMate ? kMateFollow : 1.0f;
			return std::hypot(a.x - b.x, a.y - b.y) < tol && std::fabs(a.z - b.z) < tol;
		}
	}

	// From what is held to what is wanted: expire what is not wanted (or lost its anchor, or the engine dropped), renew what lives,
	// spawn what is missing. Expiries come first. A want with no anchor (no cell, a mate not loaded here) gets nothing.
	inline std::vector<Step> Plan(const std::vector<Held>& a_held, const std::vector<Want>& a_want)
	{
		std::vector<Step> out, rest;
		std::vector<bool> met(a_want.size(), false);
		for (std::size_t h = 0; h < a_held.size(); ++h) {
			const auto& held = a_held[h];
			bool        kept = false;
			for (std::size_t w = 0; w < a_want.size() && !kept; ++w) {
				if (met[w] || a_want[w].anchor == 0 || a_want[w].anchor != held.anchor || !held.alive || !detail::Same(held.mark, a_want[w].mark)) continue;
				met[w] = kept = true;
				if (held.age >= kMarkRenewS) rest.push_back({ Act::kRenew, h, held.mark });
			}
			if (!kept) out.push_back({ Act::kExpire, h, held.mark });
		}
		for (std::size_t w = 0; w < a_want.size(); ++w)
			if (!met[w] && a_want[w].anchor != 0) rest.push_back({ Act::kSpawn, w, a_want[w].mark });
		out.insert(out.end(), rest.begin(), rest.end());
		return out;
	}
}
