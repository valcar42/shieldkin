#include "Corpses.h"

#include "BrawlBodies.h"
#include "CorpseRules.h"
#include "DeathRelay.h"
#include "Gates.h"
#include "Net.h"
#include "Npcs.h"
#include "Quests.h"
#include "Replica.h"
#include "SafeMove.h"
#include "Spawns.h"
#include "Unresolved.h"

#include <chrono>
#include <cmath>
#include <map>
#include <mutex>
#include <sstream>
#include <utility>
#include <vector>

namespace shieldkin::corpses
{
	namespace
	{
		struct Body
		{
			corpse::Lie lie;         // (its form 0: it does not lie anywhere)
			std::uint32_t stands{};  // (r1100) alive, and this NPC_: a body may be made of it; 0: not said
			double      absentSince{ -1.0 }, shownSince{ -1.0 };  // (r1100)
			bool        standIn{};
			double      movedAt{ -1e9 }, askedAt{ -1e9 };
			int         moves{};
		};
		std::mutex                    g_lock;  // (a leaf: no engine call and no other module under it)
		std::map<std::uint32_t, Body> g_bodies;
		double                        g_next = 0.0;  // (game thread)

		// (r1177, CorpseRules.h StepHold) the dead ones on this screen, by the server's form; game thread only
		struct Held
		{
			corpse::Lie       lie;
			corpse::HoldState st;
			double            noRagdoll{ -1.0 };  // its ragdoll could not be read since
			bool              noRagdollSaid{};
		};
		std::map<std::uint32_t, Held> g_held;
		double                        g_heldAt = 0.0;

		double Now() { return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count(); }

		// Moves the reference to the server's place: into the loaded cell of it, else out of sight as Npcs.cpp PlaceUnloaded does.
		bool Move(RE::Actor* a_actor, const corpse::Lie& a_l, RE::TESObjectCELL* a_cell)
		{
			auto* world = RE::TESForm::LookupByID<RE::TESWorldSpace>(a_l.space);
			auto* into = a_cell ? a_cell : world ? world->persistentCell : RE::TESForm::LookupByID<RE::TESObjectCELL>(a_l.space);
			return into && safemove::Into(a_actor, into, world, RE::NiPoint3{ a_l.x, a_l.y, a_l.z }, "corpses");
		}

		// (r1100) since when a living one is missing here, and since when its own reference is shown
		void Note(std::uint32_t a_form, double a_absent, double a_shown)
		{
			std::scoped_lock l(g_lock);
			if (const auto it = g_bodies.find(a_form); it != g_bodies.end()) {
				it->second.absentSince = a_absent, it->second.shownSince = a_shown;
				if (a_shown >= 0.0) {
					it->second.moves = 0;  // (it came up: its moves are counted anew when it is away again)
				}
			}
		}

		// The body this game shows for it: its own reference, or the one made for it.
		RE::Actor* Shown(std::uint32_t a_form)
		{
			auto* a = servermade::Made(a_form) ? spawns::Lookup(a_form) : RE::TESForm::LookupByID<RE::Actor>(quests::ToLocal(a_form));
			if (!a || a->IsDeleted() || a->IsDisabled() || !a->Is3DLoaded()) {
				a = spawns::Lookup(a_form);
			}
			return a && !a->IsDeleted() && !a->IsDisabled() && a->Is3DLoaded() ? a : nullptr;
		}

		// Ten times a second, for one the server says lies: whether it is one of `g_held`.
		void Follow(std::uint32_t a_form, const corpse::Lie& a_lie, bool a_placeLoaded)
		{
			auto*       a = Shown(a_form);
			const auto* race = a ? a->GetRace() : nullptr;
			// (a dragon's root is far from its feet's place and its death is a long clip of its own: left out)
			if (!a || !a->IsDead() || !a_placeLoaded || !race || race->data.flags.any(RE::RACE_DATA::Flag::kFlies)) {
				g_held.erase(a_form);
				return;
			}
			auto& h = g_held[a_form];
			if (h.lie.form != 0 && (h.lie.space != a_lie.space || h.lie.x != a_lie.x || h.lie.y != a_lie.y || h.lie.z != a_lie.z)) {
				h = Held{};  // (the server's word is another now)
			}
			h.lie = a_lie;
		}

		// Every frame: each of them inside the bound, or on its way there.
		void HoldAll(double a_now)
		{
			const float dt = static_cast<float>(a_now - std::exchange(g_heldAt, a_now));
			if (g_held.empty()) {
				return;
			}
			const auto&           g = gates::Get();
			const corpse::HoldCfg cfg{ g.corpseHoldBound, g.corpseHoldDrop, g.corpseHoldTries };
			for (auto& [form, h] : g_held) {
				auto* a = Shown(form);
				if (!a || !a->IsDead() || replica::SpaceOf(a) != h.lie.space) {
					continue;
				}
				const float place[3]{ h.lie.x, h.lie.y, h.lie.z };
				float       at[3]{}, vel[3]{};
				const bool  read = brawl::bodies::CorpseRoot(a, at, vel);
				if (!read) {
					h.noRagdoll = h.noRagdoll < 0.0 ? a_now : h.noRagdoll;
					if (!h.noRagdollSaid && a_now - h.noRagdoll > 3.0) {
						h.noRagdollSaid = true;
						logger::warn("corpses: '{}' {:08X} has no ragdoll in the world here for 3 s: not held (CorpseHold)", a->GetName(), form);
					}
				} else {
					h.noRagdoll = -1.0;
				}
				if (h.st.since < 0.0) {
					h.st.since = a_now;
				}
				if (read && g.corpseHold) {
					const auto s = corpse::StepHold(cfg, h.st, at, vel, place, a_now, dt);
					const float none[3]{};
					if (s.act == corpse::Hold::kSlow) {
						brawl::bodies::CorpseShift(a, none, s.dv, false);
					} else if (s.act == corpse::Hold::kGlide || s.act == corpse::Hold::kReseat) {
						const bool put = s.act == corpse::Hold::kReseat;
						const bool done = brawl::bodies::CorpseShift(a, s.shift, s.dv, put);
						if (s.begins) {
							logger::info("corpses: hold: '{}' {:08X} {:.1f} m off the server's place (level {:.0f}, height {:.0f}): {}, move {} of {}{} (CorpseHold)", a->GetName(), form,
								std::hypot(s.level, s.height) / 70.0f, s.level, s.height, put ? "put back on it" : "glides back", h.st.tries, cfg.tries, done ? "" : ", NOT written");
						}
					} else if (s.act == corpse::Hold::kFail) {
						logger::warn("corpses: FAIL: '{}' {:08X} left {:.1f} m off the server's place (level {:.0f}, height {:.0f}) after {} moves (CorpseHold)", a->GetName(), form,
							std::hypot(s.level, s.height) / 70.0f, s.level, s.height, h.st.tries);
					}
				}
				if (const int secs = corpse::RestDue(h.st, a_now)) {
					const auto  p = a->GetPosition();
					const float level = std::hypot(p.x - h.lie.x, p.y - h.lie.y);
					// (the gym and the watchers count these: `level` in metres first)
					logger::info("corpses: rest {} s: {:08X} '{}' {:.1f} m off level, height {:.0f}, at ({:.0f},{:.0f},{:.0f}), the server's ({:.0f},{:.0f},{:.0f}), farthest {:.1f} m, moves {} of {}{}{}",
						secs, form, a->GetName(), level / 70.0f, p.z - h.lie.z, p.x, p.y, p.z, h.lie.x, h.lie.y, h.lie.z, h.st.worst / 70.0f, h.st.tries, cfg.tries,
						read ? "" : ", no ragdoll", g.corpseHold ? "" : ", not held (CorpseHold=0)");
				}
			}
		}

		void Drop(std::uint32_t a_form)
		{
			spawns::OnDespawn(a_form);
			std::scoped_lock l(g_lock);
			if (const auto it = g_bodies.find(a_form); it != g_bodies.end()) {
				it->second.standIn = false;
			}
		}
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != "shieldkin.npc" || (a_event.name != "lies" && a_event.name != "stands")) {
			return;
		}
		const bool                 stands = a_event.name == "stands";
		std::vector<std::uint32_t> up;
		std::istringstream         in(a_event.payload);
		std::string                t;
		while (in >> t) {
			if (stands) {  // (r1100)
				const auto w = corpse::ParseStand(t);
				if (!w) {
					unresolved::Payload("npc stands", t);
					continue;
				}
				std::scoped_lock lock(g_lock);
				if (w->base) {
					auto& b = g_bodies[w->form];
					if (b.standIn && b.stands && b.stands != w->base) {
						up.push_back(w->form), b.standIn = false;  // (another kind now: another body)
					}
					b.stands = w->base;
				} else if (const auto it = g_bodies.find(w->form); it != g_bodies.end()) {
					it->second.stands = 0;
					if (it->second.lie.form == 0) {
						if (it->second.standIn) {
							up.push_back(w->form);
						}
						g_bodies.erase(it);
					}  // (else it died and lies there: the body made for it alive is the one that lies)
				}
				continue;
			}
			const auto l = corpse::Parse(t);
			if (!l) {
				unresolved::Payload("npc lies", t);
				continue;
			}
			std::scoped_lock lock(g_lock);
			if (!l->gone) {
				auto& b = g_bodies[l->form];
				b.lie = *l, b.moves = 0;
			} else if (const auto it = g_bodies.find(l->form); it != g_bodies.end()) {
				if (it->second.standIn) {
					up.push_back(l->form);  // (a dead body: one alive again gets a new one)
				}
				if (it->second.stands) {
					it->second = Body{ .stands = it->second.stands };
				} else {
					g_bodies.erase(it);
				}
			}
		}
		for (const auto form : up) {
			spawns::OnDespawn(form);
		}
	}

	bool ComesBack(std::uint32_t a_serverForm)
	{
		if (!gates::Get().livingPlace) {
			return false;
		}
		std::scoped_lock l(g_lock);
		const auto it = g_bodies.find(a_serverForm);
		return it != g_bodies.end() && it->second.stands != 0 && it->second.lie.form == 0 && it->second.moves < corpse::kMoves;
	}

	void OnNewSession()
	{
		std::vector<std::uint32_t> made;
		{
			std::scoped_lock l(g_lock);
			for (const auto& [form, b] : g_bodies) {
				if (b.standIn) {
					made.push_back(form);
				}
			}
			g_bodies.clear();
		}
		for (const auto form : made) {
			spawns::OnDespawn(form);
		}
	}

	void OnPreLoad()
	{
		std::scoped_lock l(g_lock);
		for (auto& [form, b] : g_bodies) {
			b.movedAt = b.askedAt = -1e9, b.moves = 0, b.absentSince = b.shownSince = -1.0;  // (a body we made is the spawns' to place again)
		}
	}

	void Update()
	{
		auto*        player = RE::PlayerCharacter::GetSingleton();
		auto*        ui = RE::UI::GetSingleton();
		const double now = Now();
		const bool dead = gates::Get().corpsePlace, living = gates::Get().livingPlace;
		if ((!dead && !living) || net::MyId() == 0 || !player || !player->Is3DLoaded() || !player->GetParentCell() || !ui ||
			ui->IsMenuOpen(RE::MainMenu::MENU_NAME) || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME)) {
			g_held.clear();  // (r1177: a load: each is seen anew)
			return;
		}
		HoldAll(now);  // (r1177: every frame)
		if (now < g_next) {
			return;
		}
		g_next = now + 0.1;
		std::map<std::uint32_t, Body> all;
		{
			std::scoped_lock l(g_lock);
			all = g_bodies;
		}
		std::erase_if(g_held, [&](const auto& x) {
			const auto it = all.find(x.first);
			return !dead || it == all.end() || it->second.lie.form == 0;  // (r1177: it lies nowhere any more)
		});
		const auto mySpace = replica::SpaceOf(player);
		int        begun = 0;  // (r1100: at most four living ones begun in one pass)
		for (const auto& [form, b] : all) {
			const bool  alive = b.lie.form == 0;  // (r1100)
			corpse::Lie lie = b.lie;
			auto*       own = servermade::Made(form) ? nullptr : RE::TESForm::LookupByID<RE::Actor>(quests::ToLocal(form));
			if (alive) {
				if (!living || (own && !own->IsDeleted() && own->Is3DLoaded() && !b.standIn)) {
					Note(form, -1.0, -1.0);
					continue;  // (shown by itself: the puppet path's)
				}
				float  at[3]{};
				double age = 0.0;
				if (!npcs::ServerPlace(form, lie.space, at, age) || age > corpse::kPlaceFresh) {
					lie.space = 0;  // (the stream has it nowhere yet: its place is not loaded)
				}
				lie.form = form, lie.base = b.stands, lie.x = at[0], lie.y = at[1], lie.z = at[2];
			} else if (!dead) {
				if (b.standIn) {
					Drop(form);  // (r1100: made alive; CorpsePlace=0 shows no dead one)
				}
				continue;
			}
			auto*        cell = lie.space == 0 ? nullptr : spawns::ReachOf(player, mySpace, lie.space, lie.x, lie.y).loaded ? spawns::CellAt(player, lie.x, lie.y) : nullptr;
			if (!alive) {
				Follow(form, lie, cell != nullptr);  // (r1177)
				if (servermade::Made(form)) {
					continue;  // (a character of the server's making: its spawn is its body, never one made or moved here)
				}
			}
			if (!own && cell) {
				unresolved::Ref(alive ? "npc stands" : "npc lies", form, unresolved::kAnyActor, alive ? "a body is made of it where it stands" : "a body is made of it where it lies", true);
			}
			auto*        in = own ? own->GetParentCell() : nullptr;
			corpse::Here h{ .placeLoaded = cell != nullptr, .standIn = b.standIn, .inMemory = own && !own->IsDeleted(), .sinceMove = now - b.movedAt, .moves = b.moves, .living = alive };
			if (h.inMemory) {
				const auto at = own->GetPosition();
				h.disabled = own->IsDisabled();
				h.dead = own->IsDead();
				h.shown = own->Is3DLoaded();
				h.persistent = own->IsPersistent();
				h.cellAttached = in && in->IsAttached();
				h.inPlaceCell = in && in == cell;
				h.off = replica::SpaceOf(own) == lie.space ? std::hypot(at.x - lie.x, at.y - lie.y) : 1e9f;
			}
			if (alive) {
				const double absentSince = h.inMemory || !cell ? -1.0 : b.absentSince < 0.0 ? now : b.absentSince;
				const double shownSince = !h.inMemory || !h.shown || h.disabled ? -1.0 : b.shownSince < 0.0 ? now : b.shownSince;
				h.absent = absentSince < 0.0 ? 0.0 : now - absentSince, h.shownFor = shownSince < 0.0 ? 0.0 : now - shownSince;
				Note(form, absentSince, shownSince);
			}
			const auto* made = b.standIn ? spawns::Lookup(form) : nullptr;
			if (!alive && ((h.inMemory && !h.dead) || (made && !made->IsDead())) && now - b.askedAt > 2.0) {
				deathrelay::Want(form);  // (its death was spent before this body came: on the one made for it, on one of before a load, or on none)
				std::scoped_lock l(g_lock);
				if (const auto it = g_bodies.find(form); it != g_bodies.end()) {
					it->second.askedAt = now;
				}
			}
			const auto act = corpse::Decide(true, h, gates::Get().corpseMoveShown, gates::Get().corpseHold);
			if (act == corpse::Act::kNone) {
				continue;
			}
			bool done = true;
			if (act == corpse::Act::kBody && alive && ++begun > 4) {
				continue;
			}
			if (act == corpse::Act::kBody) {
				spawns::OnSpawn(sk::net::Spawn{ form, lie.base, lie.space, { lie.x, lie.y, lie.z }, lie.yaw, {} });
				if (alive) {
					logger::info("corpses: {:08X} stands, alive, at ({:.0f},{:.0f},{:.0f}) in {:08X} by the server's word and is not in this game's memory: a body of {:08X} is made here (LivingPlace)",
						form, lie.x, lie.y, lie.z, cell->GetFormID(), lie.base);
				} else {
					logger::info("corpses: {:08X} lies at ({:.0f},{:.0f},{:.0f}) in {:08X} by the server's word and is not in this game's memory (its home cell has not loaded here): a body of {:08X} is made here (CorpsePlace)",
						form, lie.x, lie.y, lie.z, cell->GetFormID(), lie.base);
				}
			} else if (act == corpse::Act::kUnbody) {
				spawns::OnDespawn(form);
				logger::info("corpses: {:08X} itself {}: the body made for it goes ({})", form,
					!alive ? "lies there now" : h.shown ? std::format("is shown now, {:.0f} from the server's place", h.off) : std::string("is in memory and its place is not loaded here"),
					alive ? "LivingPlace" : "CorpsePlace");
			} else {
				const auto from = own->GetPosition();
				done = Move(own, lie, cell);
				if (done) {
					logger::info("corpses: '{}' {:08X} put where the server has it {}: ({:.0f},{:.0f},{:.0f}) from ({:.0f},{:.0f},{:.0f}), {}, move {} of {} ({})", own->GetName(), form, alive ? "alive" : "dead",
						lie.x, lie.y, lie.z, from.x, from.y, from.z, h.shown ? "shown" : "not loaded", b.moves + 1, corpse::kMoves, alive ? "LivingPlace" : "CorpsePlace");
				}
			}
			bool over = false;  // (the server's word of it ended on the net thread meanwhile: nobody else would take this body away)
			{
				std::scoped_lock l(g_lock);
				const auto it = g_bodies.find(form);
				over = it == g_bodies.end() && act == corpse::Act::kBody;
				if (done && it != g_bodies.end()) {
					if (act == corpse::Act::kMove) {
						it->second.movedAt = now, ++it->second.moves;
					} else {
						it->second.standIn = act == corpse::Act::kBody;
					}
				}
			}
			if (over) {
				spawns::OnDespawn(form);
			}
		}
	}
}
