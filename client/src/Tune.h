#pragma once
// Live-tunable numbers for fast in-game iteration (dev builds): seeded from [Tune] in
// ShieldKin.ini, changed at runtime with the console bridge ("!tune name value", "!tune" lists).
// Anything worth A/B-testing in the engine should read from here instead of a constant.

#include <map>
#include <mutex>
#include <string>

namespace shieldkin::tune
{
	inline std::mutex                    g_lock;
	inline std::map<std::string, float>  g_values;

	inline float Get(const std::string& a_name, float a_default)
	{
		std::scoped_lock l(g_lock);
		if (auto it = g_values.find(a_name); it != g_values.end()) {
			return it->second;
		}
		char buf[64]{};
		GetPrivateProfileStringA("Tune", a_name.c_str(), "", buf, sizeof buf, "Data/SKSE/Plugins/ShieldKin.ini");
		const float v = buf[0] ? std::strtof(buf, nullptr) : a_default;
		g_values[a_name] = v;
		return v;
	}

	inline void Set(const std::string& a_name, float a_value)
	{
		std::scoped_lock l(g_lock);
		g_values[a_name] = a_value;
	}

	inline std::string List()
	{
		std::scoped_lock l(g_lock);
		std::string      out;
		for (auto& [k, v] : g_values) {
			out += k + "=" + std::to_string(v) + " ";
		}
		return out;
	}
}
