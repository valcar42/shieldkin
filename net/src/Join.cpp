#include "sk/net/Join.h"

#include <chrono>
#include <cstdio>
#include <cstdlib>

namespace sk::net
{
	namespace
	{
		using Clock = std::chrono::steady_clock;

		void Pump(Host& a_host, const TransportCallbacks& a_cb, Clock::time_point a_until, const std::function<bool()>& a_done)
		{
			while (!a_done() && Clock::now() < a_until) {
				a_host.Service(a_cb, 10);
			}
		}
	}

	std::pair<std::string, std::uint16_t> SplitHostPort(std::string a_hostPort, std::uint16_t a_default)
	{
		std::uint16_t port = a_default;
		if (auto c = a_hostPort.rfind(':'); c != std::string::npos) {
			port = static_cast<std::uint16_t>(std::atoi(a_hostPort.c_str() + c + 1));
			a_hostPort.resize(c);
		}
		return { a_hostPort, port };
	}

	std::optional<Joined> JoinByInvite(const std::string& a_code, const JoinOptions& a_options, std::string* a_error,
		const std::function<void(const std::string&)>& a_log)
	{
		auto log = [&](const std::string& a_line) {
			if (a_log) a_log(a_line);
		};
		auto fail = [&](const std::string& a_why) -> std::optional<Joined> {
			if (a_error) *a_error = a_why;
			return std::nullopt;
		};
		const auto [rvh, rvp] = SplitHostPort(a_options.rendezvous);

		// Resolve from our own game socket, so the rendezvous introduces this socket's public address.
		Joined out;
		out.host = Host::Open();
		if (!out.host) return fail("couldn't open a network socket");
		std::optional<RvResolved> found;
		TransportCallbacks        rcb;
		rcb.onRaw = [&](const std::string&, std::uint16_t, const std::uint8_t* d, std::size_t n) {
			if (auto r = DecodeRvResolved(d, n)) found = *r;
		};
		auto rtt = std::chrono::milliseconds(0);
		for (int attempt = 0; attempt < 3 && !found; ++attempt) {
			const auto sent = Clock::now();
			out.host->SendRaw(rvh, rvp, EncodeRvResolve(a_code));
			Pump(*out.host, rcb, sent + std::chrono::seconds(1), [&] { return found.has_value(); });
			rtt = std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now() - sent);
		}
		if (!found) return fail("rendezvous didn't answer");
		if (!found->found) return fail("no such server (expired or mistyped)");
		out.server = found->server;
		out.address = found->server.address;
		out.port = found->server.port;
		log("invite " + a_code + " -> '" + found->server.info.name + "' at " + out.address + ":" + std::to_string(out.port));

		// Direct first. Let the server punch first: it was introduced as we got the answer, so its packets
		// need about one more rendezvous round trip to have left its router. Routers that accept
		// unsolicited packets (rather than drop them) log ours as a flow if they arrive first, and then
		// give the server's punch a different public port, so the path never opens.
		if (!a_options.relayOnly) {
			if (a_options.punch) {
				Pump(*out.host, rcb, Clock::now() + rtt * 3 / 2 + std::chrono::milliseconds(100), [] { return false; });
				for (int k = 0; k < 3; ++k) {  // now open our own NAT towards the server
					out.host->SendRaw(out.address, out.port, EncodeRvPunch());
					out.host->Service(rcb, 30);
				}
			}
			if (!out.host->ConnectTo(out.address, out.port)) return fail("couldn't start connecting");
			TransportCallbacks pcb;
			pcb.onConnect = [&](PeerHandle h) { out.connected = h; };
			Pump(*out.host, pcb, Clock::now() + std::chrono::milliseconds(static_cast<int>(a_options.relayAfter * 1000)),
				[&] { return out.connected != 0; });
			if (out.connected) return out;
			char line[96];
			std::snprintf(line, sizeof line, "no direct path after %.1f s: asking the rendezvous to relay", a_options.relayAfter);
			log(line);
		}

		// Symmetric NATs give each destination its own public port, so a punched path never opens:
		// relay through the rendezvous, from a fresh socket (the relay locks to the first address it hears).
		out.host = Host::Open();
		if (!out.host) return fail("couldn't open a network socket");
		std::optional<RvRelayed> relayed;
		TransportCallbacks       relcb;
		relcb.onRaw = [&](const std::string&, std::uint16_t, const std::uint8_t* d, std::size_t n) {
			if (auto r = DecodeRvRelayed(d, n)) relayed = *r;
		};
		for (int attempt = 0; attempt < 3 && !relayed; ++attempt) {
			out.host->SendRaw(rvh, rvp, EncodeRvRelayRequest(a_code));
			Pump(*out.host, relcb, Clock::now() + std::chrono::seconds(1), [&] { return relayed.has_value(); });
		}
		if (!relayed) return fail("relay: rendezvous didn't answer");
		if (!relayed->ok) return fail("relay: " + relayed->reason);
		out.address = relayed->address.empty() ? rvh : relayed->address;
		out.port = relayed->port;
		out.relayed = true;
		log("relay: joining through " + out.address + ":" + std::to_string(out.port));
		if (!out.host->ConnectTo(out.address, out.port)) return fail("couldn't start connecting to the relay");
		return out;
	}
}
