#include "Party.h"

#include "Net.h"

#include "sk/net/PartyCall.h"

#include <chrono>
#include <deque>
#include <mutex>

namespace shieldkin::party
{
	namespace
	{
		namespace P = sk::net::party;
		using Clock = std::chrono::steady_clock;

		struct Heard
		{
			std::uint16_t     from{};
			std::string       name;
			P::Call           call;
			Clock::time_point when;
			bool              shown{ false };
		};

		std::mutex        g_lock;
		std::deque<Heard> g_heard;  // newest first, the last 30 s
		constexpr auto    kKeep = std::chrono::seconds(30);

		bool Ini() { return GetPrivateProfileIntA("Party", "Calls", 0, "Data/SKSE/Plugins/ShieldKin.ini") != 0; }

		void Notice(std::string_view a_who, int a_kind)
		{
			RE::SendHUDMessage::ShowHUDMessage(std::format("{}: {}", a_who, P::kSay.at(static_cast<std::size_t>(a_kind))).c_str());
		}
	}

	bool Enabled()
	{
		static const bool on = Ini();
		return on;
	}

	bool Say(std::string_view a_call, std::uint32_t a_target)
	{
		auto* player = RE::PlayerCharacter::GetSingleton();
		const int kind = P::CallIndex(a_call);
		if (!Enabled() || !player || kind < 0 || net::MyId() == 0) {
			logger::info("party: call '{}' not sent (calls {}, joined {})", a_call, Enabled(), net::MyId() != 0);
			return false;
		}
		if (a_target == 0) {
			if (a_call == "target") {
				const auto* pick = RE::CrosshairPickData::GetSingleton();
				if (auto t = pick ? pick->GetActiveTarget().get() : RE::NiPointer<RE::TESObjectREFR>{}; t && t->As<RE::Actor>()) {
					a_target = t->GetFormID();
				}
			} else if (a_call == "help" || a_call == "medic" || a_call == "down") {
				a_target = player->GetFormID();
			}
		}
		const auto  p = player->GetPosition();
		P::Call     c{ kind, p.x, p.y, p.z, net::MyHeading(), a_target };
		sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(P::kPartyNs), std::string(P::kPartyCall), P::ToPayload(c) };
		net::SendReliable(sk::net::Encode(m));
		Notice("You", kind);
		logger::info("party: said {} ({})", a_call, m.payload);
		return true;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (!Enabled() || a_event.ns != P::kPartyNs || a_event.name != P::kPartyCall) {
			return;
		}
		auto c = P::FromPayload(a_event.payload);
		if (!c) {
			logger::warn("party: a call from #{} not understood: '{}'", a_event.sender, a_event.payload);
			return;
		}
		std::lock_guard lk(g_lock);
		g_heard.push_front({ a_event.sender, net::NameOf(a_event.sender), *c, Clock::now() });
		while (!g_heard.empty() && Clock::now() - g_heard.back().when > kKeep) {
			g_heard.pop_back();
		}
	}

	void Update()
	{
		if (!Enabled()) {
			return;
		}
		std::lock_guard lk(g_lock);
		for (auto& h : g_heard) {
			if (!h.shown) {
				h.shown = true;
				Notice(h.name.empty() ? std::format("#{}", h.from) : h.name, h.call.kind);
			}
		}
	}

	std::string HeardJson()
	{
		std::lock_guard lk(g_lock);
		std::string     out;
		const auto      now = Clock::now();
		for (const auto& h : g_heard) {
			const double age = std::chrono::duration<double>(now - h.when).count();
			if (age > 30.0) {
				continue;
			}
			std::string name;
			for (const char ch : h.name) {
				if (ch != '"' && ch != '\\' && static_cast<unsigned char>(ch) >= 0x20) {
					name += ch;
				}
			}
			out += std::format("{}{{\"from\":\"{}\",\"id\":{},\"call\":\"{}\",\"pos\":[{:.0f},{:.0f},{:.0f}],\"heading\":{:.3f},\"target\":\"{:08X}\",\"age\":{:.2f}}}",
				out.empty() ? "" : ",", name, h.from, P::kCalls.at(static_cast<std::size_t>(h.call.kind)), h.call.x, h.call.y, h.call.z,
				h.call.heading, h.call.target, age);
		}
		return "[" + out + "]";
	}
}
