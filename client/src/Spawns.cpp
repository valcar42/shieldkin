#include "Spawns.h"

#include "Gates.h"
#include "Net.h"
#include "Npcs.h"
#include "PhantomRules.h"
#include "Quests.h"
#include "Replica.h"
#include "ServerMadeRules.h"
#include "SpawnBook.h"
#include "Tune.h"
#include "Unresolved.h"

#include <algorithm>
#include <atomic>
#include <cmath>
#include <deque>
#include <map>
#include <mutex>
#include <set>
#include <shared_mutex>
#include <vector>

namespace shieldkin::spawns
{
	namespace
	{
		// recursive: this module holds it around engine calls that send events synchronously (ActivateRef, KillImmediate, Disable, PlaceObjectAtMe,
		// RemoveItem ...), and engine sinks read through it on the same thread (npcs::IsReplica from the death, activate and furniture sinks:
		// a std::mutex threw 'resource deadlock would occur' and killed the game, gym 2026-11-01). Re-entrant calls only read.
		// tools/test/test_sink_reentrancy.py checks it.
		std::recursive_mutex                                            g_lock;
		std::map<std::uint32_t, RE::NiPointer<RE::TESObjectREFR>> g_byNetId;  // ours and replicas
		std::map<RE::FormID, std::uint32_t>                    g_ours;      // local form id -> NetId we issued
		Book<sk::net::Spawn>                                   g_book;      // (r1033, SpawnBook.h) the server's spawns: waiting, placed, to be taken away
		std::uint16_t                                          g_counter = 0;
		std::atomic<bool>                                      g_serverPhantoms{ false };  // a server phantom told (mq-run round 59)
		// (mq-run round 50, as npcs' view: Npcs.cpp g_viewLock) AnyNetId is read by the death sinks, which can run on a thread other than
		// the game's while this module holds g_lock around an engine call that sends an event: a reader that cannot take g_lock at once
		// reads this copy (the refs' addresses, compared only), written under g_lock at the end of every change.
		std::shared_mutex                                               g_viewLock;
		struct Seen
		{
			const RE::TESObjectREFR* ref;
			Copy                     copy;
			Lost                     lost{};  // (r1079) ref null: one the engine may build again
		};
		std::vector<Seen>                                               g_view;
		Adopted                                                         g_adopted;  // (r1014) the server's id -> this game's own actor, its body here
		std::set<std::uint32_t>                                         g_fresh;  // (r1010) placed here, not yet held by the puppet path
		thread_local bool t_placing = false;  // (r1010) this thread is inside the engine's placement of a server-made character
		Copy CopyLocked(std::uint32_t a_netId) { return { a_netId, g_book.placed.contains(a_netId), g_fresh.contains(a_netId) }; }
		// (r1079) Is this the engine's rebuilt object of a body it let go with its cell? The server's from its first engine call on, before Update has
		// taken it back: held (fresh), and no unknown foe.
		bool Is(const Lost& a_lost, const RE::TESObjectREFR* a_ref)
		{
			const auto* base = a_ref && a_lost.form && a_ref->GetFormID() == a_lost.form ? a_ref->GetBaseObject() : nullptr;
			return base && base->GetFormID() == a_lost.base;
		}
		std::map<std::uint32_t, RE::FormID> g_formOf;  // (r1079) the form id each placed body had (the object forgets it)
		std::atomic<int> g_standIns{ 0 };  // (r1098) bodies here under a placed character's own id
		void Publish()  // (g_lock held)
		{
			g_standIns = static_cast<int>(std::ranges::count_if(g_byNetId, [](const auto& kv) { return !servermade::Made(kv.first); }));
			std::unique_lock v(g_viewLock);
			g_view.clear();
			for (const auto& [id, ref] : g_byNetId) {
				g_view.push_back({ ref.get(), CopyLocked(id) });
			}
			for (const auto& [id, ref] : g_adopted) {
				g_view.push_back({ ref.get(), CopyLocked(id) });
			}
			for (const auto& [id, was] : g_book.lost) {
				g_view.push_back({ nullptr, Copy{ id, true, true }, was });
			}
			for (const auto& [form, e] : g_book.earlier) {  // (r1100)
				g_view.push_back({ nullptr, Copy{ e.id, true, true }, e.was });
			}
		}
		struct PublishOnExit
		{
			~PublishOnExit() { Publish(); }
		};
		std::vector<std::pair<RE::NiPointer<RE::TESObjectREFR>, std::chrono::steady_clock::time_point>> g_deleteLater;

		// (r1033) The loaded cell a place in our space is in; null: none is loaded there. Outside, the grid's attached cells; inside, the one we are in.
		RE::TESObjectCELL* LoadedCellAt(RE::PlayerCharacter* a_player, float a_x, float a_y)
		{
			auto* own = a_player->GetParentCell();
			if (own && own->IsInteriorCell()) {
				return own;
			}
			auto*               tes = RE::TES::GetSingleton();
			auto*               grid = tes ? tes->gridCells : nullptr;
			const std::uint32_t n = grid ? grid->length : 0u;
			for (std::uint32_t x = 0; x < n; ++x) {
				for (std::uint32_t y = 0; y < n; ++y) {
					auto* cell = grid->GetCell(x, y);
					if (!cell || !cell->IsAttached()) {
						continue;
					}
					if (const auto* at = cell->GetCoordinates(); at && at->cellX == servermade::CellOf(a_x) && at->cellY == servermade::CellOf(a_y)) {
						return cell;
					}
				}
			}
			return nullptr;
		}

		// (r1079, SpawnsCellsWorld) The worldspace a body made in this loaded cell is made in: the cell's own. CreateReferenceAtLocation (SE 13625, VR
		// +0x17CC30) keeps the cell it is given only if it is an interior; for an exterior it looks the cell up in the worldspace it is given, and
		// with none it makes nothing (+0x17CCD1). Our player's is none while our player has no parent cell (dev473b: 120 tries, all refused).
		RE::TESWorldSpace* WorldOf(RE::PlayerCharacter* a_player, RE::TESObjectCELL* a_cell)
		{
			if (!gates::Get().spawnsCellsWorld) {
				return a_player->GetWorldspace();
			}
			return a_cell->IsInteriorCell() ? nullptr : a_cell->GetRuntimeData().worldSpace;
		}

		std::set<std::uint32_t> g_unshownSaid;  // (r1033) those said to stand in a loaded cell beyond the distance a body is placed at

		// Makes the actor: in its own cell (SpawnsByCell: what PlaceObjectAtMe calls, given the place, the cell and the worldspace it is in), or at our
		// player (Place moves it).
		RE::NiPointer<RE::TESObjectREFR> Make(RE::PlayerCharacter* a_player, RE::TESNPC* a_base, const sk::net::Spawn& a_s, RE::TESObjectCELL* a_cell)
		{
			if (!a_cell) {
				return a_player->PlaceObjectAtMe(a_base, false);
			}
			const RE::NiPoint3 at{ a_s.pos.x, a_s.pos.y, a_s.pos.z };
			const RE::NiPoint3 facing{ 0.0f, 0.0f, a_s.yaw };
			const auto         handle = RE::TESDataHandler::GetSingleton()->CreateReferenceAtLocation(a_base, at, facing, a_cell, WorldOf(a_player, a_cell), nullptr, nullptr,
				RE::ObjectRefHandle(), false, true);
			return handle.get();
		}

		// False: the engine made no body (r1079: said by the caller, which asks again). True: made, or it never can be (said here).
		bool Place(const sk::net::Spawn& a_s, RE::TESObjectCELL* a_cell)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* base = RE::TESForm::LookupByID<RE::TESNPC>(a_s.base);
			if (!player || !base) {
				logger::warn("spawns: cannot place {:08X} (base {:08X} missing)", a_s.netId, a_s.base);
				if (!base) {
					unresolved::Note("spawn", a_s.netId, unresolved::Kind::kCannot, std::format("no such base {:08X} in this game", a_s.base));
				}
				return true;
			}
			// (r1010, [Experimental] PuppetServerMade) the server's from inside the engine's own placement on (Npcs.cpp MindOf asks CopyOf), and
			// known by its NetId before anything else is done with it
			const bool made = gates::Get().puppetServerMade;
			t_placing = made;
			auto  ref = Make(player, base, a_s, a_cell);
			t_placing = false;
			auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
			if (!actor) {
				return false;
			}
			if (made) {
				g_byNetId[a_s.netId] = ref;
				g_book.placed[a_s.netId] = a_s;
				g_fresh.insert(a_s.netId);
				Publish();
			}
			if (a_cell) {
				const auto* in = actor->GetParentCell();
				logger::info("spawns: {:08X} made in the loaded cell {:08X} of its place: {} (SpawnsByCell)", a_s.netId, a_cell->GetFormID(),
					in == a_cell ? std::string("it stands there") : std::format("NOT THERE, the engine put it in {:08X}", in ? in->GetFormID() : 0u));
			} else {
				actor->SetPosition(RE::NiPoint3{ a_s.pos.x, a_s.pos.y, a_s.pos.z }, true);
				actor->SetAngle(RE::NiPoint3{ 0.0f, 0.0f, a_s.yaw });
			}
			replica::Silence(actor, tune::Get("npcs.restrain", 0.0f) != 0.0f);  // its authority decides everything it does
			if (made) {
				npcs::ParkUnder(actor);
				const auto* pkg = actor->GetCurrentPackage();
				logger::info("spawns: {:08X} '{}' is this game's copy of the server's {:08X}: the server's from its placement on (its package here {:08X}): never left to this game (PuppetServerMade)",
					actor->GetFormID(), actor->GetName(), a_s.netId, pkg ? pkg->GetFormID() : 0u);
			}
			for (auto item : a_s.items) {
				replica::RunOn(actor, std::format("AddItem {:08X} 1", item));
				replica::RunOn(actor, std::format("EquipItem {:08X}", item));
			}
			g_byNetId[a_s.netId] = ref;
			g_book.placed[a_s.netId] = a_s;
			g_formOf[a_s.netId] = actor->GetFormID();
			return true;
		}

		double Seconds(std::chrono::steady_clock::time_point a_t) { return std::chrono::duration<double>(a_t.time_since_epoch()).count(); }

		// (r1091, SpawnsAtPresent) where the server has each character of the book now. g_lock is NOT held while npcs is asked: its Update asks this
		// module with its own lock held.
		std::map<std::uint32_t, Present> PresentPlaces(double a_now)
		{
			std::map<std::uint32_t, Present> out;
			if (!gates::Get().spawnsAtPresent) {
				return out;
			}
			std::set<std::uint32_t> ids;
			{
				std::scoped_lock l(g_lock);
				for (const auto* records : { &g_book.pending, &g_book.placed }) {
					for (const auto& kv : *records) {
						ids.insert(kv.first);
					}
				}
			}
			for (const auto netId : ids) {
				std::uint32_t space = 0;
				float         p[3]{};
				double        age = 0.0;
				if (npcs::ServerPlace(netId, space, p, age)) {
					out[netId] = Present{ space, p[0], p[1], p[2], a_now - age };
				}
			}
			return out;
		}

		// (r1079, SpawnsCellReload; g_lock held, before anything is placed) bodies the engine let go with their cell, and those it has built again
		void FollowCells(RE::PlayerCharacter* a_player, std::uint32_t a_mySpace, std::chrono::steady_clock::time_point a_now)
		{
			if (!gates::Get().spawnsCellReload) {
				return;
			}
			std::erase_if(g_byNetId, [&](const auto& kv) {
				const auto form = g_formOf.find(kv.first);
				if (!kv.second || kv.second->GetFormID() != 0 || form == g_formOf.end() || !g_book.placed.contains(kv.first)) {
					return false;
				}
				logger::info("spawns: {:08X}'s body {:08X} was let go by this game's engine with its cell: it waits for its place again (SpawnsCellReload)", kv.first, form->second);
				g_book.LetGo(kv.first, form->second, gates::Get().spawnsLostAll);
				if (const auto w = g_book.pending.find(kv.first); w != g_book.pending.end() && gates::Get().spawnsAtPresent) {
					const auto& at = w->second;
					logger::info("spawns: {:08X}: the server has it at ({:.0f},{:.0f},{:.0f}) of {:08X}: {} (SpawnsAtPresent)", kv.first, at.pos.x, at.pos.y, at.pos.z, at.space,
						servermade::Places(ReachOf(a_player, a_mySpace, at.space, at.pos.x, at.pos.y)) ? "a body is made there" : "not loaded here, no body until it is");
				}
				g_fresh.erase(kv.first);
				g_formOf.erase(form);
				return true;
			});
			// (r1100, SpawnsLostAll) one let go before the character's last body: never its body again, whatever stands for it now
			std::erase_if(g_book.earlier, [&](const auto& kv) {
				auto* a = RE::TESForm::LookupByID<RE::Actor>(kv.first);
				if (!a || !Is(kv.second.was, a) || a->IsDeleted()) {
					return false;
				}
				logger::info("spawns: {:08X}'s earlier body {:08X} was built again by this game's engine with its cell: put away (SpawnsLostAll)", kv.second.id, kv.first);
				a->Disable();
				g_deleteLater.emplace_back(RE::NiPointer<RE::TESObjectREFR>(a), a_now + std::chrono::seconds(5));
				return true;
			});
			std::vector<std::pair<std::uint32_t, RE::NiPointer<RE::TESObjectREFR>>> back;
			for (const auto& [id, was] : g_book.lost) {
				if (auto* a = RE::TESForm::LookupByID<RE::Actor>(was.form); a && Is(was, a) && !a->IsDeleted()) {
					back.emplace_back(id, RE::NiPointer<RE::TESObjectREFR>(a));
				}
			}
			for (auto& [id, ref] : back) {
				// (r1091: one whose character is where no body is made here would stand where the cell kept it: put away, the record waits)
				const auto w = g_book.pending.find(id);
				const bool here = !gates::Get().spawnsAtPresent || w == g_book.pending.end() || servermade::Places(ReachOf(a_player, a_mySpace, w->second.space, w->second.pos.x, w->second.pos.y));
				const bool take = g_book.BuiltAgain(id, g_byNetId.contains(id), here) == Rebuilt::kTake;
				logger::info("spawns: {:08X}'s body {:08X} was built again by this game's engine with its cell: {} (SpawnsCellReload)", id, ref->GetFormID(),
					take ? "the server's, held: never left to this game" : here ? "the server's character has no use for it, put away" : "the server has the character where nothing is loaded here, put away (SpawnsAtPresent)");
				if (!take) {
					ref->Disable();
					g_deleteLater.emplace_back(ref, a_now + std::chrono::seconds(5));
					continue;
				}
				auto* actor = ref->As<RE::Actor>();
				g_byNetId[id] = ref;
				g_formOf[id] = ref->GetFormID();
				g_fresh.insert(id);
				Publish();
				npcs::HoldAcrossSwap(ref.get(), "built again with its cell");  // (Npcs.cpp restrains it anew: it remembers the body before)
				replica::Silence(actor, tune::Get("npcs.restrain", 0.0f) != 0.0f);
				npcs::ParkUnder(actor);
			}
		}
	}

	std::uint32_t Announce(RE::Actor* a_actor, RE::FormID a_base, const std::vector<std::uint32_t>& a_items)
	{
		const auto me = net::MyId();
		if (!a_actor || me == 0) {
			return 0;
		}
		std::scoped_lock l(g_lock);
		PublishOnExit    pub;
		const auto       netId = sk::net::MakeNetId(me, g_counter++);
		g_ours[a_actor->GetFormID()] = netId;
		g_byNetId[netId] = RE::NiPointer<RE::TESObjectREFR>(a_actor);
		const auto pos = a_actor->GetPosition();
		net::SendReliable(sk::net::Encode(sk::net::Spawn{ netId, a_base, replica::SpaceOf(a_actor), { pos.x, pos.y, pos.z }, a_actor->GetAngleZ(), a_items }));
		return netId;
	}

	RE::Actor* Create(RE::FormID a_base, const RE::NiPoint3& a_pos, float a_yaw, std::uint32_t& a_netId)
	{
		a_netId = 0;
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* base = RE::TESForm::LookupByID<RE::TESNPC>(a_base);
		if (!player || !base) {
			return nullptr;
		}
		auto  ref = player->PlaceObjectAtMe(base, false);
		auto* actor = ref ? ref->As<RE::Actor>() : nullptr;
		if (!actor) {
			return nullptr;
		}
		actor->SetPosition(a_pos, true);
		actor->SetAngle(RE::NiPoint3{ 0.0f, 0.0f, a_yaw });
		a_netId = Announce(actor, a_base, {});
		return actor;
	}

	void Retire(RE::Actor* a_actor)
	{
		std::scoped_lock l(g_lock);
		PublishOnExit    pub;
		if (auto it = g_ours.find(a_actor->GetFormID()); it != g_ours.end()) {
			net::SendReliable(sk::net::Encode(sk::net::Despawn{ it->second }));
			g_byNetId.erase(it->second);
			g_ours.erase(it);
		}
	}

	bool IsNetworked(const RE::TESObjectREFR* a_ref)
	{
		return a_ref && std::ranges::any_of(g_byNetId, [&](const auto& kv) { return kv.second.get() == a_ref; });
	}

	std::uint32_t NetIdOf(RE::Actor* a_actor)
	{
		std::scoped_lock l(g_lock);
		auto             it = g_ours.find(a_actor->GetFormID());
		return it != g_ours.end() ? it->second : 0;
	}

	std::uint32_t AnyNetId(RE::TESObjectREFR* a_ref)
	{
		if (std::unique_lock l(g_lock, std::try_to_lock); l.owns_lock()) {
			for (auto& [id, ref] : g_byNetId) {
				if (ref.get() == a_ref) {
					return id;
				}
			}
			for (const auto& [id, ref] : g_adopted) {
				if (ref.get() == a_ref) {
					return id;
				}
			}
			for (const auto& [id, was] : g_book.lost) {
				if (Is(was, a_ref)) {
					return id;
				}
			}
			for (const auto& [form, e] : g_book.earlier) {  // (r1100)
				if (Is(e.was, a_ref)) {
					return e.id;
				}
			}
			return 0;
		}
		std::shared_lock v(g_viewLock);  // (another thread holds g_lock: never wait on it from a sink)
		for (const auto& s : g_view) {
			if (s.ref ? s.ref == a_ref : Is(s.lost, a_ref)) {
				return s.copy.net;
			}
		}
		return 0;
	}

	Copy CopyOf(const RE::TESObjectREFR* a_ref)
	{
		const Copy unknown{ 0, t_placing, t_placing };
		if (std::unique_lock l(g_lock, std::try_to_lock); l.owns_lock()) {
			for (const auto& [id, ref] : g_byNetId) {
				if (ref.get() == a_ref) {
					return CopyLocked(id);
				}
			}
			for (const auto& [id, ref] : g_adopted) {
				if (ref.get() == a_ref) {
					return CopyLocked(id);
				}
			}
			for (const auto& [id, was] : g_book.lost) {
				if (Is(was, a_ref)) {
					return { id, true, true };
				}
			}
			for (const auto& [form, e] : g_book.earlier) {  // (r1100)
				if (Is(e.was, a_ref)) {
					return { e.id, true, true };
				}
			}
			return unknown;
		}
		std::shared_lock v(g_viewLock);
		for (const auto& s : g_view) {
			if (s.ref ? s.ref == a_ref : Is(s.lost, a_ref)) {
				return s.copy;
			}
		}
		return unknown;
	}

	void Taken(std::uint32_t a_netId)
	{
		std::scoped_lock l(g_lock);
		if (g_fresh.erase(a_netId)) {
			Publish();
		}
	}

	void OnSpawn(const sk::net::Spawn& a_spawn)
	{
		if (phantoms::IsServerPhantom(a_spawn.netId, a_spawn.base) && !g_serverPhantoms.exchange(true)) {
			logger::info("spawns: the server holds MQ105's push trial ({:08X} of {:08X}): its phantoms are the ones every game shows", a_spawn.netId, a_spawn.base);
		}
		if (!servermade::TakesSpawn(gates::Get().storyMadeSpawns, a_spawn.netId)) {
			return;
		}
		std::scoped_lock l(g_lock);
		if (const auto old = g_book.placed.find(a_spawn.netId); old != g_book.placed.end() && servermade::Renumbered(a_spawn.netId, old->second.base, a_spawn.base)) {
			g_book.retire.push_back(a_spawn.netId);  // (r1024: a restarted server's number is another character's now)
		}
		g_book.pending[a_spawn.netId] = a_spawn;
		g_book.told[a_spawn.netId] = Seconds(std::chrono::steady_clock::now());
	}

	void Streamed(std::uint32_t a_netId, std::uint32_t a_space, const RE::NiPoint3& a_pos)
	{
		std::scoped_lock l(g_lock);
		if (auto it = g_book.pending.find(a_netId); it != g_book.pending.end()) {
			it->second.space = a_space;
			it->second.pos = { a_pos.x, a_pos.y, a_pos.z };
		}
	}

	bool ServerHoldsPhantoms() { return g_serverPhantoms.load(); }

	void OnDespawn(std::uint32_t a_netId)
	{
		std::scoped_lock l(g_lock);
		g_book.retire.push_back(a_netId);
		g_book.pending.erase(a_netId);
		g_book.told.erase(a_netId);
	}

	servermade::Reach ReachOf(RE::PlayerCharacter* a_player, std::uint32_t a_mySpace, std::uint32_t a_space, float a_x, float a_y)
	{
		const auto        me = a_player->GetPosition();
		servermade::Reach r{ .oneReach = gates::Get().spawnOneReach, .byCell = gates::Get().spawnsByCell, .dx = a_x - me.x, .dy = a_y - me.y };
		auto*       cell = r.oneReach ? LoadedCellAt(a_player, a_x, a_y) : nullptr;
		const auto* ws = cell && !cell->IsInteriorCell() ? cell->GetRuntimeData().worldSpace : nullptr;
		// (a space not known on either side counts as ours, as it did for placing; r1079: ours not known, the loaded cell's)
		r.ourSpace = servermade::OurSpace(r.oneReach && gates::Get().spawnsCellsWorld, a_space, a_mySpace, ws ? ws->GetFormID() : 0u);
		r.loaded = r.ourSpace && cell != nullptr;
		return r;
	}

	bool CellLoadedAt(RE::PlayerCharacter* a_player, float a_x, float a_y)
	{
		const auto* cell = a_player ? LoadedCellAt(a_player, a_x, a_y) : nullptr;
		return cell && cell->IsAttached();
	}

	RE::TESObjectCELL* CellAt(RE::PlayerCharacter* a_player, float a_x, float a_y) { return a_player ? LoadedCellAt(a_player, a_x, a_y) : nullptr; }

	void OnNewSession()
	{
		const bool       on = gates::Get().newServerNewWorld;
		std::scoped_lock l(g_lock);
		const auto       bodies = g_byNetId.size();
		const auto       waiting = g_book.pending.size();
		if (on) {
			g_book.NewServer(true, g_byNetId);
			g_unshownSaid.clear();
			g_serverPhantoms = false;  // (this server says again whether it holds them, by their spawns)
		}
		if ((bodies || waiting) && on) {
			logger::info("spawns: a new session: {} networked actors here and {} waiting are of the server before: forgotten and taken away, this one's are told again (NewServerNewWorld)", bodies, waiting);
		} else if (bodies || waiting) {
			logger::warn("spawns: a new session: {} networked actors and {} waiting of the server before are kept (NewServerNewWorld=0)", bodies, waiting);
		}
	}

	void Update()
	{
		const auto       now = std::chrono::steady_clock::now();
		const auto       present = PresentPlaces(Seconds(now));  // (r1091; before g_lock)
		std::scoped_lock l(g_lock);
		PublishOnExit    pub;
		g_book.Follow(gates::Get().spawnsAtPresent, present);
		// Place a few per frame, only once we're in the world and share the spawn's space (spawns can
		// arrive while we're in the main menu, or elsewhere); idempotent per NetId.
		auto*      player = RE::PlayerCharacter::GetSingleton();
		auto*      ui = RE::UI::GetSingleton();
		const bool inWorld = player && player->Is3DLoaded() && ui && !ui->IsMenuOpen(RE::MainMenu::MENU_NAME) &&
		                     !ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME);
		const bool places = inWorld && PlacesNow(gates::Get().spawnsNeedServer, net::MyId() != 0);  // (r1060)
		if (static bool said = false; inWorld && places == said) {
			said = !places;
			if (said) {
				logger::info("spawns: no server is there: {} character(s) of the last one wait and are given no body here (SpawnsNeedServer, r1060)", g_book.pending.size());
			}
		}
		const auto mySpace = replica::SpaceOf(player);
		if (inWorld) {
			FollowCells(player, mySpace, now);  // (r1079)
		}
		int        placed = 0, tried = 0;  // (r1079: said by the bodies made; 473a's "placed 3" had made none)
		const bool byCell = gates::Get().spawnOneReach && gates::Get().spawnsByCell;
		for (auto it = g_book.pending.begin(); places && it != g_book.pending.end() && tried < 8;) {
			const auto& s = it->second;
			if (g_book.Retiring(s.netId)) {
				++it;  // (r1024: its old body goes below, it is placed next frame)
				continue;
			}
			if (g_byNetId.contains(s.netId)) {
				it = g_book.pending.erase(it);  // duplicate: never a second body
				continue;
			}
			// (r1033) placed where the one reach says our player would see it (ServerMadeRules.h Places; the bar asks the same, Npcs.cpp)
			const auto reach = ReachOf(player, mySpace, s.space, s.pos.x, s.pos.y);
			if (!servermade::Places(reach)) {
				if (servermade::Unshown(reach) && g_unshownSaid.insert(s.netId).second) {
					logger::info("spawns: {:08X} at ({:.0f},{:.0f}) stands in a cell loaded here, {:.0f} from our player, beyond the {:.0f} a body is placed at: not shown yet; single player would show it (SpawnsByCell=0)",
						s.netId, s.pos.x, s.pos.y, std::sqrt(reach.dx * reach.dx + reach.dy * reach.dy), servermade::kPlacedReach);
				}
				++it;  // parked until it can stand here
				continue;
			}
			const double secs = Seconds(now);
			if (!g_book.MayTry(s.netId, secs)) {
				++it;
				continue;
			}
			auto*      cell = byCell ? LoadedCellAt(player, s.pos.x, s.pos.y) : nullptr;
			const bool made = Place(s, cell);
			++tried;
			placed += made ? 1 : 0;
			if (!g_book.Tried(gates::Get().spawnsMadeOrWait, s.netId, made, secs)) {
				if (const int n = g_book.refused[s.netId].times; n == 1 || n % 40 == 0) {
					const auto* mine = player->GetParentCell();
					const auto* ws = player->GetWorldspace();
					const auto* given = cell ? WorldOf(player, cell) : nullptr;
					logger::warn("spawns: {:08X}: this game's engine made no body of it (base {:08X}, cell {:08X} of {:08X}; our player in cell {:08X} of {:08X}; try {}): it waits and is asked for again (SpawnsMadeOrWait)",
						s.netId, s.base, cell ? cell->GetFormID() : 0u, given ? given->GetFormID() : 0u, mine ? mine->GetFormID() : 0u, ws ? ws->GetFormID() : 0u, n);
				}
				++it;
				continue;
			}
			it = g_book.pending.erase(it);
		}
		if (placed) {
			logger::info("spawns: placed {} replicated actors ({} parked, {} live)", placed, g_book.pending.size(), g_byNetId.size());
		}
		while (!g_book.retire.empty()) {
			const auto id = g_book.retire.front();
			g_book.retire.pop_front();
			if (auto it = g_byNetId.find(id); it != g_byNetId.end()) {
				if (it->second && !it->second->IsDeleted()) {
					it->second->Disable();
					g_deleteLater.emplace_back(it->second, now + std::chrono::seconds(5));  // let queued engine work drain
				}
				g_byNetId.erase(it);
			}
			g_book.placed.erase(id);
			g_fresh.erase(id);
			std::erase_if(g_ours, [&](const auto& kv) { return kv.second == id; });
		}
		std::erase_if(g_deleteLater, [&](auto& p) {
			if (now < p.second) {
				return false;
			}
			if (p.first && !p.first->IsDeleted()) {
				// (r1008) the proof that a body the server took away is gone on this screen: its 3D is down
				logger::info("spawns: '{}' {:08X}, taken away by the server, is deleted here (3D still up: {})", p.first->GetName(), p.first->GetFormID(), p.first->Is3DLoaded());
				p.first->SetDelete(true);
			}
			return true;
		});
	}

	void OnPreLoad()
	{
		// (round 61, docs/re/crash-load-over-save.md) A save loads (kPreLoadGame, the game thread, before the load frees a form): every
		// networked actor here is a created reference the load reverts, so no strong reference of ours may outlive it. A replica goes back
		// to the pending list (placed again, once, after the load, from the same spawn); one we announced is gone from our game, so the
		// others are told (a despawn: their replicas go). No engine call.
		static const bool on = GetPrivateProfileIntA("Experimental", "PreLoadReleaseSpawns", 1, "Data/SKSE/Plugins/ShieldKin.ini") != 0;
		std::scoped_lock l(g_lock);
		PublishOnExit    pub;
		logger::info("spawns: a save loads: {} networked actors here ({} ours), {} parked, {} to delete; {}", g_byNetId.size(), g_ours.size(), g_book.pending.size(),
			g_deleteLater.size(), on ? "let go before the load (PreLoadReleaseSpawns)" : "kept (PreLoadReleaseSpawns=0)");
		if (!on) {
			return;
		}
		std::set<std::uint32_t> mine;
		for (const auto& [form, netId] : g_ours) {
			mine.insert(netId);
			if (gates::Get().newServerNewWorld && g_book.Retiring(netId)) {
				continue;  // (r1033: told to an earlier server; to this one the number may be another player's)
			}
			net::SendReliable(sk::net::Encode(sk::net::Despawn{ netId }));
		}
		g_book.SaveLoads(gates::Get().newServerNewWorld, mine);
		g_byNetId.clear();
		g_adopted.clear();  // (r1014: the load's aliases have other actors; Npcs.cpp asks them again)
		g_ours.clear();
		g_fresh.clear();
		g_deleteLater.clear();
	}

	std::optional<RE::NiPoint3> Centroid()
	{
		std::scoped_lock l(g_lock);
		RE::NiPoint3     sum{};
		int              n = 0;
		for (auto& [id, ref] : g_byNetId) {
			auto* a = ref ? ref->As<RE::Actor>() : nullptr;
			if (a && a->Is3DLoaded() && !a->IsDead()) {
				sum += a->GetPosition();
				++n;
			}
		}
		if (!n) {
			return std::nullopt;
		}
		return sum / static_cast<float>(n);
	}

	RE::Actor* Lookup(std::uint32_t a_netId)
	{
		std::scoped_lock l(g_lock);
		if (servermade::StoryMade(a_netId)) {
			if (const auto own = g_adopted.find(a_netId); own != g_adopted.end()) {
				return own->second ? own->second->As<RE::Actor>() : nullptr;
			}
			// (r1024) not adopted: the server's own spawn under that number, below
		}
		auto it = g_byNetId.find(a_netId);
		return it != g_byNetId.end() && it->second ? it->second->As<RE::Actor>() : nullptr;
	}

	void Adopt(Adopted a_all)
	{
		std::scoped_lock l(g_lock);
		if (!std::ranges::equal(a_all, g_adopted, [](const auto& a, const auto& b) { return a.first == b.first && a.second.get() == b.second.get(); })) {
			g_adopted.swap(a_all);  // (the old references go with a_all)
			Publish();
		}
	}

	bool EndAdoption(const RE::TESObjectREFR* a_put)
	{
		std::scoped_lock l(g_lock);
		if (!servermade::PutAwayEndsAdoption(gates::Get().holdEndsAdoption, g_adopted, a_put)) {
			return false;
		}
		Publish();
		return true;
	}

	RE::Actor* StandsIn(std::uint32_t a_id, const RE::TESObjectREFR* a_own)
	{
		return g_standIns.load(std::memory_order_relaxed) == 0 || (a_own && a_own->Is3DLoaded()) ? nullptr : Lookup(a_id);
	}

	RE::Actor* Body(std::uint32_t a_listId)
	{
		if (servermade::Made(a_listId)) {
			return Lookup(a_listId);
		}
		auto* own = RE::TESForm::LookupByID<RE::Actor>(a_listId);
		auto* stands = StandsIn(a_listId, own);
		return stands ? stands : own;
	}

	RE::Actor* OwnElseMade(std::uint32_t a_form)
	{
		auto* own = RE::TESForm::LookupByID<RE::Actor>(a_form);
		auto* stands = StandsIn(a_form, own);  // (r1100: one made alive that stands on the screen in its stead dies first)
		return stands && (!own || !stands->IsDead()) ? stands : own;
	}

	RE::FormID ShownForm(RE::FormID a_own)
	{
		if (a_own == 0 || g_standIns.load(std::memory_order_relaxed) == 0) {
			return a_own;
		}
		const auto* stands = StandsIn(a_own, RE::TESForm::LookupByID<RE::TESObjectREFR>(a_own));
		return stands ? stands->GetFormID() : a_own;
	}

	RE::TESObjectREFR* RefOf(std::uint32_t a_serverId)
	{
		if (servermade::StoryMade(a_serverId) || servermade::BySpawn(gates::Get().serverMadeShown, a_serverId)) {
			return Lookup(a_serverId);
		}
		if (!a_serverId) {
			return nullptr;
		}
		auto* own = RE::TESForm::LookupByID<RE::TESObjectREFR>(quests::ToLocal(a_serverId));
		auto* stands = StandsIn(a_serverId, own);
		return stands ? stands : own;
	}

	RE::Actor* ActorOf(std::uint32_t a_serverId)
	{
		auto* ref = RefOf(a_serverId);
		return ref ? ref->As<RE::Actor>() : nullptr;
	}

	RE::Actor* ActorVia(bool a_gate, std::uint32_t a_serverId)
	{
		return servermade::ViaSpawns(a_gate, a_serverId) ? Lookup(a_serverId) :
		       a_serverId                                ? RE::TESForm::LookupByID<RE::Actor>(quests::ToLocal(a_serverId)) :
		                                                   nullptr;
	}
}
