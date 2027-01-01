#pragma once

// Delivery guarantees (docs/design/delivery.md). Every message is one of three kinds:
//   stream  continuous state (poses, NPC positions, combat/drawn levels): unreliable, latest wins, a lost one is replaced by the next.
//   event   a one-shot happening (an attack starting, a hit, a sound): reliable (or repeated by the stream until superseded), a unique
//           id, applied once, HELD until it can be applied or until it expires; never silently dropped.
//   fact    durable state (dead, locked, open, taken, enabled, a stage, a grant, an owner): the server keeps the latest per subject,
//           sends it reliably, again to a game that joins or comes back, and the game applies it again when the subject loads.
//
// Engine-free pieces the client and the tests share:
//   Holder<Order>  orders held until due (their tick reached by the playback clock) AND applicable (the target is here), bounded
//                  (cap, expiry, apply budget per drain), applied in (tick, sender, seq) order.
//   Due            what to do with a stamped message by its tick: hold, apply now, clamp, or drop (the late/future policy).
//   Seen           a bounded "applied already" set for event ids (duplicates from a retransmit, a replay or a resend).
//   Recent         counted hashes of what arrived lately, so a resumed session's replay applies only what the drop lost.

#include "sk/net/Timeline.h"

#include <cstdint>
#include <deque>
#include <limits>
#include <map>
#include <optional>
#include <string>
#include <string_view>
#include <tuple>
#include <unordered_map>
#include <unordered_set>
#include <vector>

namespace sk::net::delivery
{
	enum class Kind : std::uint8_t
	{
		kStream,
		kEvent,
		kFact
	};

	inline std::uint64_t Fnv1a(const std::uint8_t* a_d, std::size_t a_n, std::uint64_t a_h = 1469598103934665603ull)
	{
		for (std::size_t i = 0; i < a_n; ++i) {
			a_h = (a_h ^ a_d[i]) * 1099511628211ull;
		}
		return a_h;
	}
	inline std::uint64_t Fnv1a(std::string_view a_s, std::uint64_t a_h = 1469598103934665603ull)
	{
		return Fnv1a(reinterpret_cast<const std::uint8_t*>(a_s.data()), a_s.size(), a_h);
	}

	// A held order's key: one subject (a fact about a form) or one event (sender and seq).
	inline std::uint64_t FactKey(std::string_view a_kind, std::uint32_t a_form) { return Fnv1a(a_kind) ^ (static_cast<std::uint64_t>(a_form) * 0x9E3779B97F4A7C15ull); }
	inline std::uint64_t EventKey(std::uint16_t a_sender, std::uint32_t a_seq) { return (1ull << 63) | (static_cast<std::uint64_t>(a_sender) << 32) | a_seq; }

	// ---- the late / future policy -----------------------------------------------------------------------------------------
	// `playback` is the receiver's render time on the shared timeline (server seconds minus its interpolation delay), so an event
	// lands in step with the stream it belongs to (the dragon's death after its last swing renders, not before).
	enum class Action : std::uint8_t
	{
		kHold,   // its tick is ahead of playback: wait for it
		kNow,    // due (or unstamped): apply now
		kClamp,  // too far in the future (a sender clock gone wrong): held only until playback + maxFuture, logged
		kDrop    // an event older than its expiry: dropped, logged (a fact is never dropped for lateness)
	};
	struct Policy
	{
		double maxFuture{ 2.0 };  // seconds ahead of playback beyond which a tick is not believed
		double expiry{ std::numeric_limits<double>::infinity() };  // events: how stale is still worth applying (facts: never stale)
	};
	struct Due
	{
		Action action{ Action::kNow };
		double at{ 0.0 };  // the playback time it is due at
	};
	inline Due Decide(std::uint32_t a_tick, double a_playback, Kind a_kind, const Policy& a_p)
	{
		if (a_tick == 0 || a_playback <= 0.0) {
			return { Action::kNow, a_playback };  // unstamped, or this game is not synced yet: as before (on arrival)
		}
		const double t = timeline::ToSeconds(a_tick);
		if (t > a_playback + a_p.maxFuture) {
			return { Action::kClamp, a_playback + a_p.maxFuture };
		}
		if (t > a_playback) {
			return { Action::kHold, t };
		}
		if (a_kind == Kind::kEvent && a_playback - t > a_p.expiry) {
			return { Action::kDrop, t };
		}
		return { Action::kNow, t };
	}

	// ---- held orders ------------------------------------------------------------------------------------------------------
	enum class Try : std::uint8_t
	{
		kApplied,  // done: forget it
		kWait,     // not applicable yet (the target is not here, not loaded): keep, try again later
		kDrop      // never applicable (invalid): forget it
	};

	struct HolderStats
	{
		std::uint64_t held{}, applied{}, waited{}, expired{}, evicted{}, replaced{}, dropped{};
	};

	template <class Order>
	class Holder
	{
	public:
		explicit Holder(std::size_t a_cap = 2048, double a_retry = 0.5) :
			_cap(a_cap), _retry(a_retry) {}

		// Hold `order` under `key` (the same key replaces: latest wins), due at playback time `due`, forgotten at local time
		// `expires`. At the cap the entry that expires soonest goes (counted), or the new one if it expires sooner still.
		bool Put(std::uint64_t a_key, std::uint16_t a_sender, timeline::Stamp a_stamp, double a_due, double a_expires, Order a_order)
		{
			if (auto it = _index.find(a_key); it != _index.end()) {
				_byDue.erase(it->second);
				_index.erase(it);
				++_stats.replaced;
			}
			if (_index.size() >= _cap) {
				auto victim = _byDue.end();
				for (auto it = _byDue.begin(); it != _byDue.end(); ++it) {
					if (victim == _byDue.end() || it->second.expires < victim->second.expires) {
						victim = it;
					}
				}
				if (victim == _byDue.end() || victim->second.expires > a_expires) {
					++_stats.evicted;
					return false;
				}
				_index.erase(victim->second.key);
				_byDue.erase(victim);
				++_stats.evicted;
			}
			const OrderKey ok{ a_due, a_stamp.tick, a_sender, a_stamp.seq, a_key };
			_byDue.emplace(ok, Entry{ a_key, a_expires, 0.0, std::move(a_order) });
			_index.emplace(a_key, ok);
			++_stats.held;
			return true;
		}

		// Apply what is due by `playback`, in order, calling at most `budget` applies. `now` is local time (expiry, retry pacing).
		// apply(key, order) -> Try. Returns how many were applied.
		template <class F>
		std::size_t Drain(double a_playback, double a_now, std::size_t a_budget, F&& a_apply)
		{
			std::size_t applied = 0, calls = 0;
			for (auto it = _byDue.begin(); it != _byDue.end() && std::get<0>(it->first) <= a_playback && calls < a_budget;) {
				Entry& e = it->second;
				if (a_now >= e.expires) {
					++_stats.expired;
					_index.erase(e.key);
					it = _byDue.erase(it);
					continue;
				}
				if (a_now < e.retryAt) {
					++it;
					continue;
				}
				++calls;
				const Try r = a_apply(e.key, e.order);
				if (r == Try::kWait) {
					e.retryAt = a_now + _retry;
					++_stats.waited;
					++it;
					continue;
				}
				if (r == Try::kApplied) {
					++_stats.applied;
					++applied;
				} else {
					++_stats.dropped;
				}
				_index.erase(e.key);
				it = _byDue.erase(it);
			}
			// expired entries that are not due yet still go (bounded memory: a clamp can hold one up to maxFuture)
			for (auto it = _byDue.begin(); it != _byDue.end();) {
				if (a_now >= it->second.expires) {
					++_stats.expired;
					_index.erase(it->second.key);
					it = _byDue.erase(it);
				} else {
					++it;
				}
			}
			return applied;
		}

		// The target just became applicable (its cell or 3D loaded): try it on the next drain, without waiting for the retry.
		bool Kick(std::uint64_t a_key)
		{
			const auto it = _index.find(a_key);
			if (it == _index.end()) {
				return false;
			}
			_byDue.find(it->second)->second.retryAt = 0.0;
			return true;
		}
		void KickAll()
		{
			for (auto& [k, e] : _byDue) {
				e.retryAt = 0.0;
			}
		}

		bool Erase(std::uint64_t a_key)
		{
			const auto it = _index.find(a_key);
			if (it == _index.end()) {
				return false;
			}
			_byDue.erase(it->second);
			_index.erase(it);
			return true;
		}

		// Everything held goes (its source is gone: a restarted server's old run). Returns how many.
		std::size_t Clear()
		{
			const auto n = _index.size();
			_byDue.clear();
			_index.clear();
			return n;
		}

		[[nodiscard]] bool               Contains(std::uint64_t a_key) const { return _index.contains(a_key); }
		[[nodiscard]] std::size_t        Size() const { return _index.size(); }
		[[nodiscard]] const HolderStats& Stats() const { return _stats; }

	private:
		using OrderKey = std::tuple<double, std::uint32_t, std::uint16_t, std::uint32_t, std::uint64_t>;  // due, tick, sender, seq, key
		struct Entry
		{
			std::uint64_t key{};
			double        expires{};
			double        retryAt{};
			Order         order;
		};
		std::map<OrderKey, Entry>                    _byDue;
		std::unordered_map<std::uint64_t, OrderKey> _index;
		std::size_t                                  _cap;
		double                                       _retry;
		HolderStats                                  _stats;
	};

	// ---- applied-once ---------------------------------------------------------------------------------------------------------
	// Event ids applied lately (bounded: the oldest is forgotten first). First(id) is true once per id.
	class Seen
	{
	public:
		explicit Seen(std::size_t a_cap = 4096) :
			_cap(a_cap) {}
		bool First(std::uint64_t a_id)
		{
			if (!_set.insert(a_id).second) {
				return false;
			}
			_order.push_back(a_id);
			while (_order.size() > _cap) {
				_set.erase(_order.front());
				_order.pop_front();
			}
			return true;
		}
		[[nodiscard]] std::size_t Size() const { return _set.size(); }

	private:
		std::size_t                       _cap;
		std::unordered_set<std::uint64_t> _set;
		std::deque<std::uint64_t>         _order;
	};

	// What arrived in the last `window` seconds, counted by content hash. A resumed session is sent again what the other side
	// sent it lately (the drop may have eaten some of it); each replayed copy whose twin already arrived is skipped, the rest
	// applied. Counted, so a message legitimately sent twice and received once is applied once more, not zero times.
	class Recent
	{
	public:
		explicit Recent(double a_window = 60.0, std::size_t a_cap = 8192) :
			_window(a_window), _cap(a_cap) {}

		void Note(std::uint64_t a_hash, double a_now)
		{
			Trim(a_now);
			const std::uint64_t serial = _serial++;
			_q.push_back({ a_hash, a_now, serial });
			_live[a_hash].push_back(serial);
			while (_q.size() > _cap) {
				Pop();
			}
		}
		// A replayed copy: true if its twin already arrived (skip it; the twin is used up), false if it is news (apply it).
		bool Twin(std::uint64_t a_hash, double a_now)
		{
			Trim(a_now);
			const auto it = _live.find(a_hash);
			if (it == _live.end()) {
				return false;
			}
			it->second.pop_front();  // the oldest unused twin
			if (it->second.empty()) {
				_live.erase(it);
			}
			return true;
		}
		[[nodiscard]] std::size_t Size() const { return _q.size(); }

	private:
		struct Arrival
		{
			std::uint64_t hash;
			double        at;
			std::uint64_t serial;
		};
		void Trim(double a_now)
		{
			while (!_q.empty() && a_now - _q.front().at > _window) {
				Pop();
			}
		}
		void Pop()
		{
			const Arrival a = _q.front();
			_q.pop_front();
			if (auto it = _live.find(a.hash); it != _live.end() && it->second.front() == a.serial) {  // (not used up by a twin)
				it->second.pop_front();
				if (it->second.empty()) {
					_live.erase(it);
				}
			}
		}
		double                                                       _window;
		std::size_t                                                  _cap;
		std::uint64_t                                                _serial{ 0 };
		std::deque<Arrival>                                          _q;
		std::unordered_map<std::uint64_t, std::deque<std::uint64_t>> _live;
	};

	// ---- optimistic actions with a recorded undo (docs/design/delivery.md "Rollback, scoped honestly" (a)) ------------------------------
	// Only classes whose undo is exact, local and invisible to the story may be optimistic: shown at once, undone if the server refuses
	// (or never answers). Anything that moves items, pays, credits or runs a script waits for the grant (interaction-arbitration.md).
	inline bool MayBeOptimistic(std::string_view a_class)
	{
		constexpr std::string_view kOptimistic[] = { "door", "lock", "act2", "rotor", "sit", "mount" };
		for (auto c : kOptimistic) {
			if (c == a_class) {
				return true;
			}
		}
		return false;  // take, quest, cont, harvest, talk, own*, give, kill credit, grants, stages: wait for the server
	}

	template <class Undo>
	class Optimistic
	{
	public:
		// Shown already; `undo` puts it back. False (nothing recorded) for a class that must wait for the grant instead.
		bool Begin(std::uint64_t a_id, std::string_view a_class, Undo a_undo, double a_now, double a_timeout = 2.2)
		{
			if (!MayBeOptimistic(a_class)) {
				return false;
			}
			_open[a_id] = Entry{ std::move(a_undo), a_now + a_timeout };
			return true;
		}
		// The server granted it: nothing to undo (a repeat grant is ignored).
		bool Grant(std::uint64_t a_id)
		{
			if (_open.erase(a_id) == 0) {
				return false;
			}
			++_committed;
			return true;
		}
		// The server refused it: the undo to run (none if it was already settled).
		std::optional<Undo> Deny(std::uint64_t a_id)
		{
			const auto it = _open.find(a_id);
			if (it == _open.end()) {
				return std::nullopt;
			}
			auto u = std::move(it->second.undo);
			_open.erase(it);
			++_undone;
			return u;
		}
		// No answer in time: treated as refused (the server's state wins; it will tell us the winner's outcome).
		std::vector<Undo> Expire(double a_now)
		{
			std::vector<Undo> out;
			for (auto it = _open.begin(); it != _open.end();) {
				if (a_now >= it->second.until) {
					out.push_back(std::move(it->second.undo));
					it = _open.erase(it);
					++_undone;
				} else {
					++it;
				}
			}
			return out;
		}
		[[nodiscard]] std::size_t Open() const { return _open.size(); }
		[[nodiscard]] std::uint64_t Committed() const { return _committed; }
		[[nodiscard]] std::uint64_t Undone() const { return _undone; }

	private:
		struct Entry
		{
			Undo   undo;
			double until{};
		};
		std::map<std::uint64_t, Entry> _open;
		std::uint64_t                  _committed{ 0 }, _undone{ 0 };
	};
}
