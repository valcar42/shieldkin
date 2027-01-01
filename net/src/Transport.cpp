#include "sk/net/Transport.h"

#include <enet/enet.h>

#include <cstdlib>
#include <mutex>
#include <unordered_map>

namespace sk::net
{
	namespace
	{
		std::once_flag g_init;
		thread_local const TransportCallbacks* t_cb = nullptr;  // the callbacks of the Service() running on this thread

		bool Resolve(ENetAddress& a_out, const std::string& a_address, std::uint16_t a_port)
		{
			if (a_address == "255.255.255.255") {
				a_out.host = ENET_HOST_BROADCAST;
			} else if (enet_address_set_host_ip(&a_out, a_address.c_str()) != 0 && enet_address_set_host(&a_out, a_address.c_str()) != 0) {
				return false;
			}
			a_out.port = a_port;
			return true;
		}

		// ENet hands every datagram on the socket to this first: ours (kRawMagic) are taken out.
		int ENET_CALLBACK Intercept(ENetHost* a_host, ENetEvent*)
		{
			const auto* d = a_host->receivedData;
			const auto  n = a_host->receivedDataLength;
			if (!PeekRaw(d, n)) {
				return 0;  // ENet's own
			}
			if (t_cb && t_cb->onRaw) {
				char ip[64]{};
				enet_address_get_host_ip(&a_host->receivedAddress, ip, sizeof ip);
				t_cb->onRaw(ip, a_host->receivedAddress.port, d, n);
			}
			return 1;
		}

		class EnetHost final : public Host
		{
		public:
			explicit EnetHost(ENetHost* a_host) :
				_host(a_host) { _host->intercept = Intercept; }

			~EnetHost() override
			{
				if (_host) {
					enet_host_destroy(_host);
				}
			}

			void Service(const TransportCallbacks& a_cb, std::uint32_t a_timeoutMs) override
			{
				ENetEvent ev;
				t_cb = &a_cb;
				struct Reset { ~Reset() { t_cb = nullptr; } } reset;
				while (enet_host_service(_host, &ev, a_timeoutMs) > 0) {
					a_timeoutMs = 0;  // drain the rest without blocking
					switch (ev.type) {
					case ENET_EVENT_TYPE_CONNECT:
						{
							const auto id = _nextId++;
							ev.peer->data = reinterpret_cast<void*>(static_cast<std::uintptr_t>(id));
							// Detect vanished peers (crash, cable pull) in 3–8 s instead of ENet's ~30 s default.
							enet_peer_timeout(ev.peer, 0, 3000, 8000);
							// SK_NET_NO_THROTTLE (default ON since 21 Dec, build 458; =0 restores ENet's throttle): ENet's packet throttle is
							// off for every peer, so the unreliable streams' delivery depends only on the network (tools/netsim's loss and
							// delay), not on how busy this host is. The throttle drops unreliable packets as the measured round trip grows,
							// and a loaded host's round trips grow: one game then misses seconds of the server's stream that another game
							// receives, and its characters jump (the tenet: every screen the same). Until now it was off only in the headless
							// suites' servers, so a real server on a busy host kept it. Evidence: out/reports/r920/NOTES.md red (c), the
							// game PC at load 18-26, cart-horse stream: throttle on 5 of 14 runs lose 17 batches for two of three games,
							// throttle off 0 of 14; the same signature as the 2 s arrival jumps in docs/design/mq-run.md. The call also tells
							// the remote peer (ENet's throttle-configure command), so one side setting it covers both directions.
							if (const char* nt = std::getenv("SK_NET_NO_THROTTLE"); !(nt && *nt == '0')) {
								enet_peer_throttle_configure(ev.peer, ENET_PEER_PACKET_THROTTLE_INTERVAL, 0, 0);
							}
							_peers[id] = ev.peer;
							if (a_cb.onConnect) {
								a_cb.onConnect(id);
							}
							break;
						}
					case ENET_EVENT_TYPE_RECEIVE:
						if (a_cb.onReceive) {
							a_cb.onReceive(IdOf(ev.peer), ev.packet->data, ev.packet->dataLength);
						}
						enet_packet_destroy(ev.packet);
						break;
					case ENET_EVENT_TYPE_DISCONNECT:
						{
							const auto id = IdOf(ev.peer);
							_peers.erase(id);
							if (a_cb.onDisconnect) {
								a_cb.onDisconnect(id);
							}
							break;
						}
					default:
						break;
					}
				}
			}

			void Send(PeerHandle a_peer, Channel a_channel, const std::vector<std::uint8_t>& a_data) override
			{
				if (auto it = _peers.find(a_peer); it != _peers.end()) {
					enet_peer_send(it->second, static_cast<enet_uint8>(a_channel), MakePacket(a_channel, a_data));
				}
			}

			void SendMany(const std::uint32_t* a_peers, std::size_t a_count, Channel a_channel, const std::vector<std::uint8_t>& a_data) override
			{
				ENetPacket* packet = MakePacket(a_channel, a_data);
				for (std::size_t i = 0; packet && i < a_count; ++i) {
					if (auto it = _peers.find(a_peers[i]); it != _peers.end()) {
						enet_peer_send(it->second, static_cast<enet_uint8>(a_channel), packet);
					}
				}
				if (packet && packet->referenceCount == 0) {
					enet_packet_destroy(packet);  // nobody took it
				}
			}

			void Broadcast(Channel a_channel, const std::vector<std::uint8_t>& a_data, PeerHandle a_except) override
			{
				for (auto& [id, peer] : _peers) {
					if (id != a_except) {
						enet_peer_send(peer, static_cast<enet_uint8>(a_channel), MakePacket(a_channel, a_data));
					}
				}
			}

			void Disconnect(PeerHandle a_peer) override
			{
				if (auto it = _peers.find(a_peer); it != _peers.end()) {
					enet_peer_disconnect_later(it->second, 0);
				}
			}

			void Flush() override { enet_host_flush(_host); }

			void SendRaw(const std::string& a_address, std::uint16_t a_port, const std::vector<std::uint8_t>& a_data) override
			{
				ENetAddress addr{};
				if (!Resolve(addr, a_address, a_port)) {
					return;
				}
				ENetBuffer b{};
				b.data = const_cast<std::uint8_t*>(a_data.data());
				b.dataLength = a_data.size();
				enet_socket_send(_host->socket, &addr, &b, 1);
			}

			bool ConnectTo(const std::string& a_address, std::uint16_t a_port) override
			{
				ENetAddress addr{};
				return Resolve(addr, a_address, a_port) && enet_host_connect(_host, &addr, static_cast<std::size_t>(Channel::kCount), 0);
			}

			std::uint32_t RoundTripMs(PeerHandle a_peer) const override
			{
				auto it = _peers.find(a_peer);
				// The latest sample, not ENet's slow-moving average: after a lag spike the average stays
				// inflated for many seconds, which would keep a recovered player marked as lagging.
				return it != _peers.end() ? it->second->lastRoundTripTime : 0;
			}

			// Client side: the server connection is registered on CONNECT like any other peer.
			ENetHost* raw() { return _host; }

		private:
			static PeerHandle IdOf(ENetPeer* a_peer)
			{
				return static_cast<PeerHandle>(reinterpret_cast<std::uintptr_t>(a_peer->data));
			}

			static ENetPacket* MakePacket(Channel a_channel, const std::vector<std::uint8_t>& a_data)
			{
				const enet_uint32 flags = a_channel == Channel::kReliable ? ENET_PACKET_FLAG_RELIABLE : ENET_PACKET_FLAG_UNSEQUENCED;
				return enet_packet_create(a_data.data(), a_data.size(), flags);
			}

			ENetHost*                                  _host;
			std::unordered_map<PeerHandle, ENetPeer*> _peers;
			PeerHandle                                 _nextId{ 1 };
		};

		class EnetDatagram final : public Datagram
		{
		public:
			explicit EnetDatagram(ENetSocket a_s) :
				_s(a_s) {}
			~EnetDatagram() override { enet_socket_destroy(_s); }

			bool Receive(std::vector<std::uint8_t>& a_out, From& a_from) override
			{
				std::uint8_t buf[1500];
				ENetBuffer   b{};
				b.data = buf;
				b.dataLength = sizeof buf;
				ENetAddress addr{};
				const int   n = enet_socket_receive(_s, &addr, &b, 1);
				if (n <= 0) {
					return false;
				}
				char ip[64]{};
				enet_address_get_host_ip(&addr, ip, sizeof ip);
				a_from = { ip, addr.port };
				a_out.assign(buf, buf + n);
				return true;
			}

			void SendTo(const std::string& a_address, std::uint16_t a_port, const std::vector<std::uint8_t>& a_data) override
			{
				ENetAddress addr{};
				if (!Resolve(addr, a_address, a_port)) {
					return;
				}
				ENetBuffer b{};
				b.data = const_cast<std::uint8_t*>(a_data.data());
				b.dataLength = a_data.size();
				enet_socket_send(_s, &addr, &b, 1);
			}

		private:
			ENetSocket _s;
		};

		void InitOnce()
		{
			std::call_once(g_init, [] {
				enet_initialize();
				std::atexit(enet_deinitialize);
			});
		}
	}

	std::unique_ptr<Host> Host::Listen(std::uint16_t a_port, std::size_t a_maxPeers)
	{
		InitOnce();
		ENetAddress addr{};
		addr.host = ENET_HOST_ANY;
		addr.port = a_port;
		auto* h = enet_host_create(&addr, a_maxPeers, static_cast<std::size_t>(Channel::kCount), 0, 0);
		return h ? std::make_unique<EnetHost>(h) : nullptr;
	}

	std::unique_ptr<Host> Host::Open()
	{
		InitOnce();
		auto* h = enet_host_create(nullptr, 1, static_cast<std::size_t>(Channel::kCount), 0, 0);
		return h ? std::make_unique<EnetHost>(h) : nullptr;
	}

	std::unique_ptr<Host> Host::Connect(const std::string& a_address, std::uint16_t a_port)
	{
		auto h = Open();
		if (!h || !h->ConnectTo(a_address, a_port)) {
			return nullptr;
		}
		return h;
	}

	std::unique_ptr<Datagram> Datagram::Bind(std::uint16_t a_port)
	{
		InitOnce();
		const ENetSocket s = enet_socket_create(ENET_SOCKET_TYPE_DATAGRAM);
		if (s == ENET_SOCKET_NULL) {
			return nullptr;
		}
		ENetAddress addr{};
		addr.host = ENET_HOST_ANY;
		addr.port = a_port;
		enet_socket_set_option(s, ENET_SOCKOPT_REUSEADDR, 1);
		if (enet_socket_bind(s, &addr) != 0) {
			enet_socket_destroy(s);
			return nullptr;
		}
		enet_socket_set_option(s, ENET_SOCKOPT_NONBLOCK, 1);
		return std::make_unique<EnetDatagram>(s);
	}

	std::unique_ptr<Datagram> Datagram::Open()
	{
		InitOnce();
		const ENetSocket s = enet_socket_create(ENET_SOCKET_TYPE_DATAGRAM);
		if (s == ENET_SOCKET_NULL) {
			return nullptr;
		}
		ENetAddress addr{};
		addr.host = ENET_HOST_ANY;
		addr.port = ENET_PORT_ANY;
		enet_socket_bind(s, &addr);
		enet_socket_set_option(s, ENET_SOCKOPT_NONBLOCK, 1);
		enet_socket_set_option(s, ENET_SOCKOPT_BROADCAST, 1);
		return std::make_unique<EnetDatagram>(s);
	}
}
