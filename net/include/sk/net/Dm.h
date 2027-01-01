#pragma once
// DM Lite wire format (PLAN 6.10a, server-rs/src/dm.rs documents the whole exchange): the payload strings of the
// shieldkin.dm ModEvents, written and read in one place so the game and the tests agree with the server.

#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <optional>
#include <sstream>
#include <string>
#include <vector>

namespace sk::net::dm
{
	inline constexpr const char* kNs = "shieldkin.dm";

	namespace detail
	{
		inline std::string F(float v)
		{
			char b[32];
			std::snprintf(b, sizeof b, "%.2f", static_cast<double>(v));
			return b;
		}
		inline std::string H(std::uint32_t v)
		{
			char b[16];
			std::snprintf(b, sizeof b, "%08X", v);
			return b;
		}
		inline std::vector<std::string> Words(const std::string& s)
		{
			std::istringstream       in(s);
			std::vector<std::string> out;
			for (std::string w; in >> w;) out.push_back(w);
			return out;
		}
		inline std::uint32_t Hex(const std::string& s) { return static_cast<std::uint32_t>(std::strtoul(s.c_str(), nullptr, 16)); }
		inline float         Num(const std::string& s) { return std::strtof(s.c_str(), nullptr); }
	}

	// apply  "<jid> <by session> <fresh 0|1> <kind> <args...>"      revert "<jid> <kind> <args...>"
	struct Order
	{
		std::uint32_t jid{};
		std::uint16_t by{};
		bool          fresh{};
		std::string   kind, args;
	};

	inline std::optional<Order> ParseOrder(const std::string& a_payload, bool a_apply)
	{
		std::istringstream in(a_payload);
		Order              o;
		unsigned           by = 0;
		int                fresh = 0;
		if (!(in >> o.jid)) return std::nullopt;
		if (a_apply && !(in >> by >> fresh)) return std::nullopt;
		if (!(in >> o.kind)) return std::nullopt;
		std::getline(in, o.args);
		const auto b = o.args.find_first_not_of(' ');
		o.args = b == std::string::npos ? std::string() : o.args.substr(b);
		o.by = static_cast<std::uint16_t>(by);
		o.fresh = fresh != 0;
		return o;
	}

	struct Summon
	{
		bool          ally{};
		std::uint32_t base{}, count{}, space{};
		float         x{}, y{}, z{}, yaw{};
	};

	inline std::string Format(const Summon& s)
	{
		using namespace detail;
		char sp[16];
		std::snprintf(sp, sizeof sp, "%X", s.space);
		return std::string(s.ally ? "ally " : "enemy ") + H(s.base) + " " + std::to_string(s.count) + " " + sp + " " + F(s.x) + " " + F(s.y) + " " + F(s.z) + " " + F(s.yaw);
	}

	inline std::optional<Summon> ParseSummon(const std::string& a)
	{
		using namespace detail;
		auto w = Words(a);
		if (w.size() != 8) return std::nullopt;
		return Summon{ w[0] == "ally", Hex(w[1]), static_cast<std::uint32_t>(std::atoi(w[2].c_str())), Hex(w[3]), Num(w[4]), Num(w[5]), Num(w[6]), Num(w[7]) };
	}

	struct Endpoint
	{
		std::uint32_t space{};
		float         x{}, y{}, z{};
	};

	struct Portal
	{
		std::string name;
		bool        oneWay{};
		Endpoint    a, b;
	};

	inline std::string Format(const Portal& p)
	{
		using namespace detail;
		char sa[16], sb[16];
		std::snprintf(sa, sizeof sa, "%X", p.a.space);
		std::snprintf(sb, sizeof sb, "%X", p.b.space);
		return p.name + (p.oneWay ? " 1 " : " 0 ") + sa + " " + F(p.a.x) + " " + F(p.a.y) + " " + F(p.a.z) + " " + sb + " " + F(p.b.x) + " " + F(p.b.y) + " " + F(p.b.z);
	}

	inline std::optional<Portal> ParsePortal(const std::string& a)
	{
		using namespace detail;
		auto w = Words(a);
		if (w.size() != 10) return std::nullopt;
		return Portal{ w[0], w[1] == "1", { Hex(w[2]), Num(w[3]), Num(w[4]), Num(w[5]) }, { Hex(w[6]), Num(w[7]), Num(w[8]), Num(w[9]) } };
	}

	// A camp as ordered: the kit's name, where it stands, and every piece at its absolute, ground-snapped place.
	struct CampPiece
	{
		std::uint32_t base{};
		float         x{}, y{}, z{}, yaw{};  // yaw in radians
	};

	struct Camp
	{
		std::string            kit;
		std::uint32_t          space{};
		float                  x{}, y{}, z{}, yaw{};
		std::vector<CampPiece> pieces;
	};

	inline std::string Format(const Camp& c)
	{
		using namespace detail;
		char sp[16];
		std::snprintf(sp, sizeof sp, "%X", c.space);
		std::string out = c.kit + " " + sp + " " + F(c.x) + " " + F(c.y) + " " + F(c.z) + " " + F(c.yaw) + " " + std::to_string(c.pieces.size());
		for (auto& p : c.pieces) out += " " + H(p.base) + " " + F(p.x) + " " + F(p.y) + " " + F(p.z) + " " + F(p.yaw);
		return out;
	}

	inline std::optional<Camp> ParseCamp(const std::string& a)
	{
		using namespace detail;
		auto w = Words(a);
		if (w.size() < 7) return std::nullopt;
		const auto n = static_cast<std::size_t>(std::atoi(w[6].c_str()));
		if (w.size() != 7 + 5 * n) return std::nullopt;
		Camp c{ w[0], Hex(w[1]), Num(w[2]), Num(w[3]), Num(w[4]), Num(w[5]), {} };
		for (std::size_t k = 0; k < n; ++k) {
			const auto* p = &w[7 + 5 * k];
			c.pieces.push_back({ Hex(p[0]), Num(p[1]), Num(p[2]), Num(p[3]), Num(p[4]) });
		}
		return c;
	}
}
