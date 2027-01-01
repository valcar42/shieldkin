#pragma once
// Thin ENet transport: one Host type for server and client. Callbacks run on the thread that
// calls Service(); the game client drives it from its own network thread.

#include "sk/net/Protocol.h"

#include <functional>
#include <memory>
#include <string>

namespace sk::net
{
	using PeerHandle = std::uint32_t;  // transport-level connection id (not the player id)

	struct TransportCallbacks
	{
		std::function<void(PeerHandle)>                                        onConnect;
		std::function<void(PeerHandle)>                                        onDisconnect;
		std::function<void(PeerHandle, const std::uint8_t*, std::size_t)>     onReceive;
		// Rendezvous datagrams (kRawMagic) arriving on the game socket, outside any ENet connection.
		std::function<void(const std::string&, std::uint16_t, const std::uint8_t*, std::size_t)> onRaw;
	};

	class Host
	{
	public:
		static std::unique_ptr<Host> Listen(std::uint16_t a_port, std::size_t a_maxPeers);
		static std::unique_ptr<Host> Connect(const std::string& a_address, std::uint16_t a_port);
		// A client socket that isn't connected yet: talk to the rendezvous from it first (so the game
		// port's NAT mapping is the one the rendezvous sees), then ConnectTo the server.
		static std::unique_ptr<Host> Open();

		virtual ~Host() = default;

		// Pumps the network for up to a_timeoutMs and dispatches callbacks.
		virtual void Service(const TransportCallbacks& a_cb, std::uint32_t a_timeoutMs) = 0;
		virtual void Send(PeerHandle a_peer, Channel a_channel, const std::vector<std::uint8_t>& a_data) = 0;
		virtual void Broadcast(Channel a_channel, const std::vector<std::uint8_t>& a_data, PeerHandle a_except) = 0;
		virtual void Disconnect(PeerHandle a_peer) = 0;
		virtual void Flush() = 0;
		[[nodiscard]] virtual std::uint32_t RoundTripMs(PeerHandle a_peer) const = 0;
		// A plain datagram from the game socket (rendezvous traffic and hole punching).
		virtual void SendRaw(const std::string& a_address, std::uint16_t a_port, const std::vector<std::uint8_t>& a_data) = 0;
		virtual bool ConnectTo(const std::string& a_address, std::uint16_t a_port) = 0;
		// (r949) The same message to each of these peers: one packet they share. A peer that is gone is passed over, as in Send.
		virtual void SendMany(const std::uint32_t* a_peers, std::size_t a_count, Channel a_channel, const std::vector<std::uint8_t>& a_data) = 0;
	};

	// A plain non-blocking UDP socket for LAN discovery (beside the ENet game port).
	class Datagram
	{
	public:
		struct From
		{
			std::string   address;  // dotted IPv4
			std::uint16_t port{ 0 };
		};
		static std::unique_ptr<Datagram> Bind(std::uint16_t a_port);  // server: answer queries on this port
		static std::unique_ptr<Datagram> Open();                       // browser: any port, broadcast allowed

		virtual ~Datagram() = default;
		// One waiting datagram, if any (never blocks).
		virtual bool Receive(std::vector<std::uint8_t>& a_out, From& a_from) = 0;
		// a_address "255.255.255.255" broadcasts on the local network.
		virtual void SendTo(const std::string& a_address, std::uint16_t a_port, const std::vector<std::uint8_t>& a_data) = 0;
	};
}
