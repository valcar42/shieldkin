#pragma once
// Joining a server by invite code (PLAN 6.31), shared by the game client and the test bots so both
// run the same sequence: resolve the code at the rendezvous (from our own game socket), let the
// server punch first, punch back, connect directly; if no direct path opens (symmetric NAT), ask the
// rendezvous to relay and connect through it.

#include "sk/net/Transport.h"

#include <functional>
#include <memory>
#include <optional>
#include <string>

namespace sk::net
{
	struct JoinOptions
	{
		std::string rendezvous{ "127.0.0.1" };  // host[:port]
		bool        punch{ true };              // false: skip our own punch (the server still punches towards us)
		bool        relayOnly{ false };         // skip the direct attempt (tests)
		double      relayAfter{ 3.0 };          // seconds to wait for a direct connection before relaying
	};

	struct Joined
	{
		std::unique_ptr<Host> host;
		PeerHandle            connected{ 0 };  // already connected (the direct probe): send Hello now; 0 = wait for onConnect
		std::string           address;         // where the ENet connection goes (the server, or the relay)
		std::uint16_t         port{ 0 };
		bool                  relayed{ false };
		RvServer              server;          // what the rendezvous knows about it
	};

	// Splits "host[:port]"; the port defaults to the rendezvous port.
	std::pair<std::string, std::uint16_t> SplitHostPort(std::string a_hostPort, std::uint16_t a_default = kRendezvousPort);

	// Blocks for up to a few seconds. On failure returns nullopt with a player-readable *a_error
	// ("no such server (expired or mistyped)", "rendezvous didn't answer", a relay refusal...).
	// a_log receives progress lines (for logs and test assertions).
	std::optional<Joined> JoinByInvite(const std::string& a_code, const JoinOptions& a_options, std::string* a_error,
		const std::function<void(const std::string&)>& a_log = {});
}
