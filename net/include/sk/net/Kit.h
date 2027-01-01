#pragma once
// Prefab kits for DM Lite camps (PLAN 6.10a): JSON lists of vanilla base objects with transforms relative to a kit origin
// and heading. Engine-free, so the layout is tested without the game (net/tests/dm_test.cpp); the client snaps each piece
// to the ground and places it (client/src/Dm.cpp).
//
//   { "name": "Bandit Camp", "max_slope": 30, "radius": 600,
//     "pieces": [ { "base": "000800DE", "x": 0, "y": 0, "z": 0, "yaw": 0, "snap": true }, ... ] }
//
// Kit frame: x to the right, y forward (the way the kit faces), z above the ground (when "snap": above the ground the piece
// snaps to; otherwise above the kit origin). yaw is degrees, clockwise from the kit's heading. A base is a load-order form
// id in hex (Skyrim.esm numbering for the vanilla ones).

#include <cmath>
#include <cstdint>
#include <cstdlib>
#include <map>
#include <memory>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace sk::net::kit
{
	// ---- a small JSON reader (objects, arrays, strings, numbers, true/false/null) -------------------

	struct Json
	{
		enum class Type { kNull, kBool, kNumber, kString, kArray, kObject } type{ Type::kNull };
		bool                          b{};
		double                        n{};
		std::string                   s;
		std::vector<Json>             a;
		std::map<std::string, Json>   o;

		const Json* Find(const std::string& k) const
		{
			auto it = o.find(k);
			return type == Type::kObject && it != o.end() ? &it->second : nullptr;
		}
	};

	namespace detail
	{
		struct Parser
		{
			std::string_view t;
			std::size_t      i{};
			bool             bad{};
			int              depth{};

			void Ws()
			{
				while (i < t.size() && (t[i] == ' ' || t[i] == '\n' || t[i] == '\t' || t[i] == '\r')) ++i;
			}

			bool Eat(char c)
			{
				Ws();
				if (i < t.size() && t[i] == c) {
					++i;
					return true;
				}
				return false;
			}

			std::string Str()
			{
				std::string out;
				if (!Eat('"')) {
					bad = true;
					return out;
				}
				while (i < t.size() && t[i] != '"') {
					char c = t[i++];
					if (c == '\\' && i < t.size()) {
						const char e = t[i++];
						switch (e) {
						case 'n': c = '\n'; break;
						case 't': c = '\t'; break;
						case 'r': c = '\r'; break;
						case 'u': i = (std::min)(i + 4, t.size()); c = '?'; break;
						default: c = e; break;
						}
					}
					out.push_back(c);
				}
				if (i >= t.size()) bad = true;
				++i;
				return out;
			}

			Json Value()
			{
				Json v;
				Ws();
				if (i >= t.size() || ++depth > 16) {
					bad = true;
					return v;
				}
				const char c = t[i];
				if (c == '{') {
					++i;
					v.type = Json::Type::kObject;
					if (!Eat('}')) {
						do {
							Ws();
							auto k = Str();
							if (!Eat(':')) bad = true;
							v.o[k] = Value();
						} while (!bad && Eat(','));
						if (!Eat('}')) bad = true;
					}
				} else if (c == '[') {
					++i;
					v.type = Json::Type::kArray;
					if (!Eat(']')) {
						do v.a.push_back(Value());
						while (!bad && Eat(','));
						if (!Eat(']')) bad = true;
					}
				} else if (c == '"') {
					v.type = Json::Type::kString;
					v.s = Str();
				} else if (t.substr(i, 4) == "true" || t.substr(i, 5) == "false") {
					v.type = Json::Type::kBool;
					v.b = t[i] == 't';
					i += v.b ? 4 : 5;
				} else if (t.substr(i, 4) == "null") {
					i += 4;
				} else {
					const std::string rest(t.substr(i, 32));
					char*             end = nullptr;
					v.n = std::strtod(rest.c_str(), &end);
					if (end == rest.c_str()) {
						bad = true;
					} else {
						v.type = Json::Type::kNumber;
						i += static_cast<std::size_t>(end - rest.c_str());
					}
				}
				--depth;
				return v;
			}
		};
	}

	inline std::optional<Json> ParseJson(std::string_view a_text)
	{
		detail::Parser p{ a_text };
		Json           v = p.Value();
		p.Ws();
		if (p.bad || p.i != a_text.size()) {
			return std::nullopt;
		}
		return v;
	}

	// ---- kits --------------------------------------------------------------------------------------

	struct Piece
	{
		std::uint32_t base{};
		float         x{}, y{}, z{}, yaw{};  // yaw in degrees
		bool          snap{ true };
	};

	struct Kit
	{
		std::string        name;
		float              maxSlope{ 30.0f };  // degrees: a site steeper than this (across `radius`) is refused
		float              radius{ 600.0f };
		std::vector<Piece> pieces;
	};

	inline constexpr std::size_t kMaxPieces = 128;  // the server's limit (server-rs/src/dm.rs)

	inline std::optional<Kit> ParseKit(std::string_view a_json, std::string* a_err = nullptr)
	{
		auto fail = [&](const char* why) -> std::optional<Kit> {
			if (a_err) *a_err = why;
			return std::nullopt;
		};
		auto j = ParseJson(a_json);
		if (!j || j->type != Json::Type::kObject) return fail("not a JSON object");
		Kit  k;
		auto num = [](const Json& o, const char* key, float def) {
			const Json* v = o.Find(key);
			return v && v->type == Json::Type::kNumber ? static_cast<float>(v->n) : def;
		};
		if (auto* n = j->Find("name"); n && n->type == Json::Type::kString) k.name = n->s;
		k.maxSlope = num(*j, "max_slope", k.maxSlope);
		k.radius = num(*j, "radius", k.radius);
		auto* ps = j->Find("pieces");
		if (!ps || ps->type != Json::Type::kArray || ps->a.empty()) return fail("no pieces");
		if (ps->a.size() > kMaxPieces) return fail("too many pieces");
		for (auto& p : ps->a) {
			auto* b = p.Find("base");
			if (p.type != Json::Type::kObject || !b || b->type != Json::Type::kString) return fail("a piece has no base");
			char*       end = nullptr;
			const auto  id = static_cast<std::uint32_t>(std::strtoul(b->s.c_str(), &end, 16));
			if (b->s.empty() || *end || id == 0) return fail("a piece's base is not a hex form id");
			Piece pc;
			pc.base = id;
			pc.x = num(p, "x", 0), pc.y = num(p, "y", 0), pc.z = num(p, "z", 0), pc.yaw = num(p, "yaw", 0);
			if (auto* s = p.Find("snap"); s && s->type == Json::Type::kBool) pc.snap = s->b;
			k.pieces.push_back(pc);
		}
		return k;
	}

	// A piece placed in the world: its horizontal place and heading; z is the ground height plus `lift` when the piece
	// snaps (the engine fills the ground in), or the origin's z plus `lift` when not.
	struct Placed
	{
		std::uint32_t base{};
		float         x{}, y{}, z{}, yaw{};  // yaw in radians (the engine's)
		float         lift{};
		bool          snap{};
	};

	// Skyrim: forward = (sin h, cos h), right = (cos h, -sin h) for a heading h (radians, clockwise from north).
	inline std::vector<Placed> Layout(const Kit& a_kit, float a_ox, float a_oy, float a_oz, float a_heading)
	{
		constexpr float kDeg = 3.14159265358979f / 180.0f;
		const float     fx = std::sin(a_heading), fy = std::cos(a_heading), rx = std::cos(a_heading), ry = -std::sin(a_heading);
		std::vector<Placed> out;
		for (auto& p : a_kit.pieces) {
			out.push_back({ p.base, a_ox + rx * p.x + fx * p.y, a_oy + ry * p.x + fy * p.y, a_oz, a_heading + p.yaw * kDeg, p.z, p.snap });
		}
		return out;
	}

	// Slope of a site from ground heights sampled around it (the centre first, then points on the circle): the steepest
	// rise over run, in degrees. A sample the ground wasn't found for (NaN) is skipped.
	inline float SlopeDegrees(const std::vector<std::pair<float, float>>& a_distAndHeight /* (run from centre, height) */, float a_centre)
	{
		float worst = 0.0f;
		for (auto& [run, h] : a_distAndHeight) {
			if (std::isnan(h) || run <= 1.0f) continue;
			worst = (std::max)(worst, std::atan2(std::fabs(h - a_centre), run) * 180.0f / 3.14159265358979f);
		}
		return worst;
	}
}
