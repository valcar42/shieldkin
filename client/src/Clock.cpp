#include "Clock.h"

#include "Avatars.h"
#include "Gates.h"
#include "Net.h"
#include "NewRun.h"
#include "Quests.h"
#include "Replica.h"

#include "sk/net/ClockSlew.h"
#include "sk/net/ServerTick.h"
#include "sk/net/World.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdlib>
#include <deque>
#include <format>
#include <map>
#include <mutex>
#include <optional>
#include <sstream>
#include <string>
#include <vector>

#undef GetObject  // windows.h maps it to GetObjectA

namespace shieldkin::clock
{
	namespace
	{
		using SClock = std::chrono::steady_clock;
		using namespace std::chrono_literals;

		constexpr const char* kNs = "shieldkin.clock";
		constexpr const char* kIni = "Data/SKSE/Plugins/ShieldKin.ini";

		constexpr auto   kStateEvery = 5s;
		constexpr auto   kTickEvery = 100ms;
		constexpr double kDeadbandSecs = 4.0;      // game seconds: closer than this is "in step"
		constexpr double kSlewMaxSecs = 3600.0;    // game seconds: a larger difference is snapped, not slewed
		constexpr double kSnapMinSecs = 30.0;      // game seconds: where a snap is free (loading, interior), anything over this is snapped
		constexpr auto   kForceSnapAfter = 20s;    // a difference too large to slew is snapped outdoors after this long
		constexpr auto   kLoadWindow = 45s;        // after a game load / the first time from the server, snaps are free
		constexpr auto   kWeatherFresh = 12s;      // the server answers every state; a weather not heard for this long is let go
		constexpr double kPartySnapSecs = 300.0;   // a jump of the party's clock larger than this (game seconds) is made behind a fade
		constexpr float  kTravelFollowRange = 4096.0f;

		struct Target
		{
			bool              have{};
			double            days{};
			double            scale{ 20.0 };
			SClock::time_point at{};
			std::string       reason;
			std::uint64_t     seq{};
			bool              hasTick{};  // (round 447) the server tick `days` held at (a new server's `time`/`rested`): followed by the tick
			std::uint64_t     tick{};
		};

		// (round 447) The word at a_i as a server tick, if there is one (an old server's message has none).
		std::optional<std::uint64_t> TickWord(const std::vector<std::string>& a_w, std::size_t a_i)
		{
			if (a_i >= a_w.size() || a_w[a_i].empty() || a_w[a_i].find_first_not_of("0123456789") != std::string::npos || a_w[a_i].size() > 19) {
				return std::nullopt;
			}
			return std::strtoull(a_w[a_i].c_str(), nullptr, 10);
		}

		Target MakeTarget(double a_days, double a_scale, SClock::time_point a_at, std::string a_reason, std::uint64_t a_seq, std::optional<std::uint64_t> a_tick)
		{
			Target t{ true, a_days, a_scale, a_at, std::move(a_reason), a_seq };
			t.hasTick = a_tick.has_value();
			t.tick = a_tick.value_or(0);
			return t;
		}

		struct WeatherMsg
		{
			std::uint32_t      form{};
			SClock::time_point at{};
		};

		struct Ask
		{
			std::string req, who, kind;
			int         hours{};
		};

		std::mutex                    g_lock;
		std::deque<sk::net::ModEvent> g_inbox;
		newrun::Owed g_newRun;  // (under g_lock; r1097) what only the game thread touches is dropped where the inbox is taken

		Target                         g_target;
		std::map<std::uint32_t, WeatherMsg> g_weather;  // exterior worldspace (server form id) -> the weather the party has there
		bool                           g_forced = false;  // we gave this game a weather (and must let go of it)
		SClock::time_point             g_nextState{}, g_lastTick{}, g_snapWindowUntil{}, g_pendingSince{}, g_lastWeather{};
		bool                           g_pending = false;
		double                         g_set = 0.0;       // the timescale we last wrote
		double                         g_worst = 0.0;     // the largest difference since we were last in step (game seconds)
		std::string                    g_state = "off";
		std::string                    g_last;
		std::uint64_t                  g_snaps = 0, g_corrections = 0, g_rests = 0, g_asks = 0;
		double                         g_err = 0.0;       // the difference now: the party's minus ours (game seconds)
		sk::net::clockslew::Slew       g_slew;            // the rate controller: the pull plus this engine's learned trim (kept across loads: the same engine)
		SClock::time_point             g_slewAt{};        // its last step

		// the scale watch: a timescale changed by a console or a mod (stable for 2 s)
		double             g_scaleSeen = 0.0;
		SClock::time_point g_scaleSince{}, g_ignoreScaleUntil{};

		// Wait / Sleep as a party action
		bool                g_menuWas = false;
		std::atomic<int>    g_hoursChoice{ -1 };
		std::atomic<int>    g_answer{ -1 };
		std::string         g_asking, g_askKind;      // the request we made (waiting for the party)
		SClock::time_point  g_askingAt{};
		std::optional<Ask>  g_ask;                    // a request of another's we are to answer
		bool                g_boxOpen = false;
		std::uint64_t       g_reqs = 0;
		constexpr int       kHours[] = { 1, 3, 8, 24 };

		// the party's jump of the clock, made behind a fade
		struct Party
		{
			enum class Step { kIdle, kFadingOut, kFadingIn } step{ Step::kIdle };
			SClock::time_point at{};
		} g_party;

		// a fast travel of ours, told to the server once we have settled at the other end
		struct Travel
		{
			bool               on{};
			double             hours{};
			SClock::time_point at{};
		} g_travel;

		// a party fast travel to follow
		struct Pull
		{
			enum class Step { kIdle, kFading, kMoving } step{ Step::kIdle };
			SClock::time_point at{};
			std::uint16_t      by{};
			std::uint32_t      space{};
		} g_pull;

		std::string Name(std::uint16_t a_id)
		{
			const auto n = net::NameOf(a_id);
			return n.empty() ? std::format("#{}", a_id) : n;
		}

		void Hud(const std::string& a_text) { RE::SendHUDMessage::ShowHUDMessage(a_text.c_str()); }

		void Send(const char* a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		std::vector<std::string> Words(const std::string& a_s)
		{
			std::istringstream       in(a_s);
			std::vector<std::string> out;
			for (std::string w; in >> w;) {
				out.push_back(std::move(w));
			}
			return out;
		}

		double Num(const std::vector<std::string>& a_w, std::size_t a_i, double a_def = 0.0)
		{
			if (a_i >= a_w.size()) {
				return a_def;
			}
			char*      end = nullptr;
			const auto v = std::strtod(a_w[a_i].c_str(), &end);
			return end && end != a_w[a_i].c_str() && std::isfinite(v) ? v : a_def;
		}

		std::uint32_t Hex(const std::vector<std::string>& a_w, std::size_t a_i) { return a_i < a_w.size() ? static_cast<std::uint32_t>(std::strtoul(a_w[a_i].c_str(), nullptr, 16)) : 0u; }

		// --- the engine's calendar ---------------------------------------------------------------------------------

		bool Ready(RE::Calendar* a_c) { return a_c && a_c->gameHour && a_c->gameDaysPassed && a_c->timeScale; }

		// Game days passed, as one number (the day count and the hour): the hour global is what a console `set gamehour` and the sky
		// follow, so the day is taken as the whole number nearest (daysPassed - hour/24).
		double LocalDays(RE::Calendar* a_c)
		{
			const double h = a_c->gameHour->value;
			const double d = a_c->gameDaysPassed->value;
			return std::round(d - h / 24.0) + h / 24.0;
		}

		void AddDays(RE::Calendar* a_c, long a_k)
		{
			if (!a_c->gameDay || !a_c->gameMonth || !a_c->gameYear || a_k == 0 || std::labs(a_k) > 200000) {
				return;
			}
			long day = std::lround(a_c->gameDay->value), month = std::lround(a_c->gameMonth->value), year = std::lround(a_c->gameYear->value);
			const auto dim = [](long a_m) { return static_cast<long>(RE::Calendar::DAYS_IN_MONTH[std::clamp(a_m, 0L, 11L)]); };
			for (; a_k > 0; --a_k) {
				if (++day > dim(month)) {
					day = 1;
					if (++month > 11) {
						month = 0, ++year;
					}
				}
			}
			for (; a_k < 0; ++a_k) {
				if (--day < 1) {
					if (--month < 0) {
						month = 11, --year;
					}
					day = dim(month);
				}
			}
			a_c->gameDay->value = static_cast<float>(day), a_c->gameMonth->value = static_cast<float>(month), a_c->gameYear->value = static_cast<float>(year);
		}

		// Sets this game's time of day, date and days passed to a_days at once.
		void SetLocal(RE::Calendar* a_c, double a_days)
		{
			const double day = std::floor(a_days);
			const double hour = (a_days - day) * 24.0;
			const long   k = static_cast<long>(day - std::floor(LocalDays(a_c)));
			a_c->gameHour->value = static_cast<float>(hour);
			a_c->gameDaysPassed->value = static_cast<float>(a_days);
			// (rawDaysPassed is the whole days only: the engine's update makes daysPassed = raw + hour/24. Writing the fraction too doubled it: gym
			// batch-1104-2149 world-clock read daysPassed 1.387 at hour 16.65, so every snap landed a day high and the game snapped again and again.)
			a_c->rawDaysPassed = static_cast<float>(day);
			if (k != 0) {
				AddDays(a_c, k);
				a_c->midnightsPassed = static_cast<std::uint32_t>(std::max<long>(0, static_cast<long>(a_c->midnightsPassed) + k));
			}
		}

		void SetScale(RE::Calendar* a_c, double a_scale)
		{
			a_c->timeScale->value = static_cast<float>(a_scale);
			g_set = a_c->timeScale->value;
		}

		// The party's clock now: (round 447) the server's function of its tick as this game estimates it (sk/net/ServerTick.h: the same
		// on every screen for the same server tick, whenever the message arrived), else (an old server, the gate off, no sync answer
		// yet) from the message's arrival as before.
		double TargetNow(SClock::time_point a_now)
		{
			double     serverSecs = 0.0;
			const bool synced = g_target.hasTick && net::ServerTickSeconds(&serverSecs);
			return sk::net::servertick::TargetDays(g_target.days, g_target.scale, g_target.hasTick, g_target.tick, gates::Get().serverTick, synced, serverSecs,
				std::chrono::duration<double>(a_now - g_target.at).count());
		}

		// --- where we are ----------------------------------------------------------------------------------------------

		struct Place
		{
			std::uint32_t ws{};    // the exterior worldspace (server form id), 0 inside
			std::uint32_t cell{};  // the interior cell, 0 outside
			bool          interior{};
			float         x{}, y{};
		};

		Place PlaceNow(RE::PlayerCharacter* a_p)
		{
			Place p;
			auto* cell = a_p->GetParentCell();
			p.interior = cell && cell->IsInteriorCell();
			if (p.interior) {
				p.cell = quests::ToServer(cell->GetFormID());
				if (!p.cell) {
					p.cell = cell->GetFormID();
				}
			} else if (auto* ws = a_p->GetWorldspace()) {
				p.ws = quests::ToServer(ws->GetFormID());
				if (!p.ws) {
					p.ws = ws->GetFormID();
				}
			}
			p.x = a_p->GetPositionX(), p.y = a_p->GetPositionY();
			return p;
		}

		std::uint32_t WeatherNow()
		{
			auto* sky = RE::Sky::GetSingleton();
			if (!sky || !sky->currentWeather) {
				return 0;
			}
			const auto s = quests::ToServer(sky->currentWeather->GetFormID());
			return s ? s : sky->currentWeather->GetFormID();
		}

		bool Loading()
		{
			auto* ui = RE::UI::GetSingleton();
			return !ui || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) || ui->IsMenuOpen(RE::MainMenu::MENU_NAME);
		}

		// --- fades (as the party's door follow does) ---------------------------------------------------------------------

		void Queue(std::string a_native, std::uint32_t a_target, std::vector<sk::net::CmdArg> a_args)
		{
			sk::net::EngineCmd c;
			c.native = std::move(a_native), c.target = a_target, c.args = std::move(a_args);
			quests::OnCommand(std::move(c));
		}

		sk::net::CmdArg Bool(bool a_v)
		{
			sk::net::CmdArg a;
			a.kind = sk::net::CmdArg::Kind::kBool, a.i = a_v;
			return a;
		}

		sk::net::CmdArg Float(float a_v)
		{
			sk::net::CmdArg a;
			a.kind = sk::net::CmdArg::Kind::kFloat, a.f = a_v;
			return a;
		}

		sk::net::CmdArg Form(std::uint32_t a_v)
		{
			sk::net::CmdArg a;
			a.kind = sk::net::CmdArg::Kind::kForm, a.form = a_v;
			return a;
		}

		void Fade(bool a_out)
		{
			Queue(a_out && REL::Module::IsVR() ? "Game.FadeOutGameRemain" : "Game.FadeOutGame", 0, { Bool(a_out), Bool(true), Float(0.0f), Float(0.5f) });
		}

		// --- boxes -------------------------------------------------------------------------------------------------------

		class Clicked : public RE::IMessageBoxCallback
		{
		public:
			explicit Clicked(std::atomic<int>* a_to) :
				to(a_to) {}
			void Run(std::uint8_t a_button) override
			{
				g_boxOpen = false;
				*to = a_button;
			}
			std::atomic<int>* to;
		};

		void ShowBox(const std::string& a_body, const std::vector<std::string>& a_buttons, std::atomic<int>* a_to)
		{
			auto* box = RE::UIMessageDataFactory::Create<RE::MessageBoxData>();
			if (!box) {
				return;
			}
			box->bodyText = a_body.c_str();
			for (const auto& b : a_buttons) {
				box->buttonText.push_back(b.c_str());
			}
			box->callback = RE::make_smart<Clicked>(a_to);
			box->isCancellable = true;
			box->verticalButtons = true;
			RE::MessageBoxMenu::QueueMessage(box);
			g_boxOpen = true;
		}

		bool PlayerFree(RE::PlayerCharacter* a_p)
		{
			auto* ui = RE::UI::GetSingleton();
			return a_p && ui && !a_p->IsInCombat() && !a_p->IsDead() && !ui->GameIsPaused();
		}

		// --- the net's events --------------------------------------------------------------------------------------------

		void StartPartySnap(const std::string& a_note)
		{
			if (g_party.step != Party::Step::kIdle) {
				return;
			}
			Hud(a_note);
			Fade(true);
			g_party.step = Party::Step::kFadingOut, g_party.at = SClock::now();
			g_last = a_note;
		}

		void Handle(const sk::net::ModEvent& a_e, SClock::time_point a_now)
		{
			const auto w = Words(a_e.payload);
			auto*      cal = RE::Calendar::GetSingleton();
			if (a_e.name == "time") {
				const double days = Num(w, 0), scale = Num(w, 1, 20.0);
				if (!(scale >= 1.0 && scale <= 100.0)) {
					return;
				}
				const bool        first = !g_target.have;
				const std::string reason = w.size() > 3 ? w[3] : "sync";
				const double      before = Ready(cal) && g_target.have ? (days - LocalDays(cal)) * 86400.0 : 0.0;
				g_target = MakeTarget(days, scale, a_now, reason, static_cast<std::uint64_t>(Num(w, 2)), TickWord(w, 4));
				if (first) {
					g_snapWindowUntil = a_now + kLoadWindow;
					logger::info("clock: the party's clock: day {:.4} (hour {:.2}), timescale {}{}", days, (days - std::floor(days)) * 24.0, scale,
						Ready(cal) ? std::format("; this game: day {:.4} (hour {:.2})", LocalDays(cal), cal->gameHour->value) : std::string());
				}
				if (!first && (reason == "travel" || reason == "set") && std::abs(before) > kPartySnapSecs) {
					StartPartySnap(reason == "travel" ? "The party fast travelled: time passes." : "The time of day changes.");
				}
			} else if (a_e.name == "weather") {
				const auto ws = Hex(w, 0), form = Hex(w, 1);
				if (ws && form) {
					auto& m = g_weather[ws];
					if (m.form != form) {
						logger::info("clock: the party's weather in {:08X} is {:08X}", ws, form);
					}
					m = WeatherMsg{ form, a_now };
				}
			} else if (a_e.name == "rested" && w.size() >= 6) {
				const double days = Num(w, 3), scale = Num(w, 4, 20.0);
				if (scale >= 1.0 && scale <= 100.0) {
					g_target = MakeTarget(days, scale, a_now, "rest", static_cast<std::uint64_t>(Num(w, 5)), TickWord(w, 6));
					++g_rests;
					g_asking.clear();
					StartPartySnap(std::format("The party {} {} hours.", w[1] == "sleep" ? "sleeps" : "waits", static_cast<int>(Num(w, 2))));
				}
			} else if (a_e.name == "restask" && w.size() >= 5) {
				g_ask = Ask{ w[0], w[1], w[2], static_cast<int>(Num(w, 3)) };
				++g_asks;
			} else if (a_e.name == "restdeny" && w.size() >= 2) {
				g_asking.clear();
				const auto& why = w[1];
				const auto  detail = w.size() > 2 && w[2] != "-" ? w[2] : std::string();
				std::string note = why == "realm"      ? "Time can't be moved in the Realm."
				                   : why == "apart"    ? "Everyone has to be together to wait or sleep." + (detail.empty() ? std::string() : " Not here: " + detail)
				                   : why == "refused"  ? detail + " would rather not wait now."
				                   : why == "busy"     ? "The party is already deciding on a rest."
				                   : why == "cooldown" ? "The party only just rested."
				                                       : "The party can't rest now.";
				std::replace(note.begin(), note.end(), '_', ' ');
				Hud(note);
				g_last = note;
				logger::info("clock: rest refused: {} {}", why, detail);
			} else if (a_e.name == "travelled" && w.size() >= 6) {
				// <by> <hours> <space> <cell> <x> <y> <z>
				const auto by = static_cast<std::uint16_t>(Num(w, 0));
				Hud(std::format("{} fast travelled.", Name(by)));
				g_pull.by = by, g_pull.space = Hex(w, 2);
				g_pull.step = Pull::Step::kFading;  // checked (range, space, free) in Update; reset there if it does not apply
				g_pull.at = a_now;
			}
		}

		void Inbox(SClock::time_point a_now)
		{
			std::deque<sk::net::ModEvent> in;
			{
				std::scoped_lock l(g_lock);
				in.swap(g_inbox);
				if (g_newRun.Take()) {
					newrun::Dropped("clock", g_weather.size() + (g_target.have ? 1 : 0) + (g_ask ? 1 : 0));
					g_weather.clear(), g_ask.reset();
					g_target.have = false;  // (its time of day: the new server says its own at the join)
				}
			}
			for (const auto& e : in) {
				Handle(e, a_now);
			}
		}

		// --- following the party's clock ----------------------------------------------------------------------------------

		void Tick(RE::PlayerCharacter* a_p, RE::Calendar* a_c, SClock::time_point a_now)
		{
			auto* ui = RE::UI::GetSingleton();
			if (!g_target.have || !ui || ui->GameIsPaused() || g_party.step != Party::Step::kIdle) {
				return;
			}
			const bool loading = Loading();
			const auto place = PlaceNow(a_p);
			const bool freeSnap = loading || place.interior || a_now < g_snapWindowUntil;
			const bool host = net::IsWorldHost();

			// A timescale changed under us (a console, a mod): the world host's is the party's new one once it has held for 2 s (until then
			// the sync leaves it alone); anyone else's is put back by the lines below at once.
			const double observed = a_c->timeScale->value;
			if (host && std::abs(observed - g_set) > 0.05 && a_now >= g_ignoreScaleUntil && observed >= 1.0 && observed <= 100.0 && std::abs(observed - g_target.scale) > 0.05) {
				if (std::abs(observed - g_scaleSeen) > 0.05) {
					g_scaleSeen = observed, g_scaleSince = a_now;
				} else if (a_now - g_scaleSince >= 2s) {
					logger::info("clock: this game's timescale was changed to {:.2f} (it was {:.2f}): told to the server", observed, g_target.scale);
					Send("scale", std::format("{:.3f}", observed));
					g_ignoreScaleUntil = a_now + 3s;
					g_set = observed;
				}
				return;
			}
			if (std::abs(observed - g_set) > 0.05 && !host) {
				logger::info("clock: this game's timescale was changed to {:.2f}; the party's is {:.2f}: put back", observed, g_target.scale);
			}
			g_scaleSeen = observed;

			const double cur = LocalDays(a_c);
			const double err = (TargetNow(a_now) - cur) * 86400.0;  // game seconds we are behind (negative: ahead)
			g_err = err;
			g_worst = (std::max)(g_worst, std::abs(err));
			const double scale = g_target.scale;
			const double abserr = std::abs(err);

			// (the rate controller, sk/net/ClockSlew.h: the pull plus a trim learned for this engine, whose clock never runs at exactly the
			// timescale it is given. The pull alone left all three gym games 9 to 33 game seconds ahead for good: "slewing", never in step.)
			const double stepDt = g_slewAt == SClock::time_point{} ? 0.0 : std::chrono::duration<double>(a_now - g_slewAt).count();
			if (abserr <= kDeadbandSecs) {
				g_slewAt = a_now;
				const double want = g_slew.Step(err, scale, stepDt);
				if (g_state != "synced") {
					if (g_worst > 60.0) {
						++g_corrections;
						logger::info("clock: back in step (the difference was up to {:.0f} game seconds, {:.1f} game hours; this engine's trim {:+.2f}%)", g_worst,
							g_worst / 3600.0, g_slew.trim * 100.0);
					}
					g_worst = 0.0;
				}
				g_state = "synced", g_pending = false;
				if (std::abs(observed - want) > 0.02 && a_now >= g_ignoreScaleUntil) {
					SetScale(a_c, want);
				}
				return;
			}
			if (abserr <= kSlewMaxSecs && !(freeSnap && abserr > kSnapMinSecs)) {
				g_slewAt = a_now;
				const double want = g_slew.Step(err, scale, stepDt);
				if (std::abs(want - observed) > 0.02) {
					SetScale(a_c, want);
				}
				g_state = "slewing", g_pending = false;
				return;
			}
			g_slewAt = {};  // (a jump: not a step of the controller's)
			// too large to slew, or free to jump: snap it where that isn't jarring
			if (!g_pending) {
				g_pending = true, g_pendingSince = a_now;
			}
			if (freeSnap || a_now - g_pendingSince >= kForceSnapAfter) {
				logger::info("clock: snapping from day {:.4} (hour {:.2}) to the party's day {:.4} (hour {:.2}): {} game seconds {} ({})", cur, a_c->gameHour->value, TargetNow(a_now),
					(TargetNow(a_now) - std::floor(TargetNow(a_now))) * 24.0, std::llround(abserr), err > 0 ? "ahead" : "back", loading ? "behind a load" : place.interior ? "indoors" : a_now < g_snapWindowUntil ? "just after a load" : "waited 20 s");
				SetLocal(a_c, TargetNow(a_now));
				SetScale(a_c, scale * (1.0 + g_slew.trim));
				++g_snaps;
				++g_corrections;
				g_state = "synced", g_pending = false, g_worst = 0.0;
			} else {
				g_state = "pending";
			}
		}

		// --- the weather ------------------------------------------------------------------------------------------------

		void WeatherTick(RE::PlayerCharacter* a_p, SClock::time_point a_now)
		{
			auto* sky = RE::Sky::GetSingleton();
			if (!sky || !a_p->GetParentCell()) {
				return;
			}
			const auto place = PlaceNow(a_p);
			if (place.interior || !place.ws) {
				return;  // an interior has no sky of its own to follow
			}
			const auto it = g_weather.find(place.ws);
			const bool fresh = it != g_weather.end() && a_now - it->second.at < kWeatherFresh;
			if (fresh) {
				auto local = quests::ToLocal(it->second.form);
				if (!local) {
					local = it->second.form;
				}
				auto* w = RE::TESForm::LookupByID<RE::TESWeather>(local);
				if (w && sky->currentWeather != w && sky->overrideWeather != w) {
					const bool abrupt = Loading() || a_now < g_snapWindowUntil;
					logger::info("clock: weather {:08X} -> {:08X} (the party's){}", sky->currentWeather ? sky->currentWeather->GetFormID() : 0u, local, abrupt ? " at once" : "");
					sky->SetWeather(w, true, abrupt);
					g_forced = true;
				}
			} else if (g_forced) {
				logger::info("clock: no weather given for {:08X} for {} s: letting go of the one we were given", place.ws, std::chrono::duration_cast<std::chrono::seconds>(kWeatherFresh).count());
				sky->ReleaseWeatherOverride();
				g_forced = false;
			}
		}

		// --- wait and sleep ---------------------------------------------------------------------------------------------

		void RestTick(RE::PlayerCharacter* a_p)
		{
			auto* ui = RE::UI::GetSingleton();
			const bool open = ui->IsMenuOpen(RE::SleepWaitMenu::MENU_NAME);
			if (!g_asking.empty() && SClock::now() - g_askingAt > 40s) {
				g_asking.clear();  // (no answer: the server did not hear, or does not run the clock)
			}
			if (open && g_target.have && !g_menuWas && g_asking.empty() && !g_boxOpen && g_hoursChoice.load() < 0) {
				// The vanilla menu would move this game's clock alone. A party action instead: close it, ask how long.
				auto* st = a_p->AsActorState();
				const auto s = st ? st->GetSitSleepState() : RE::SIT_SLEEP_STATE::kNormal;
				g_askKind = s == RE::SIT_SLEEP_STATE::kWantToSleep || s == RE::SIT_SLEEP_STATE::kWaitingForSleepAnim || s == RE::SIT_SLEEP_STATE::kIsSleeping ? "sleep" : "wait";
				if (auto* q = RE::UIMessageQueue::GetSingleton()) {
					q->AddMessage(RE::SleepWaitMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
				}
				ShowBox(std::format("{} for how long? The whole party {} together.", g_askKind == "sleep" ? "Sleep" : "Wait", g_askKind == "sleep" ? "sleeps" : "waits"),
					{ "1 hour", "3 hours", "8 hours", "24 hours", "Never mind" }, &g_hoursChoice);
				logger::info("clock: the {} menu was closed: asking the party instead", g_askKind);
			}
			g_menuWas = open;
			if (const int c = g_hoursChoice.exchange(-1); c >= 0) {
				if (c < static_cast<int>(std::size(kHours))) {
					g_asking = std::format("w{}-{}", net::MyId(), ++g_reqs);
					g_askingAt = SClock::now();
					Send("rest", std::format("{} {} {}", g_asking, g_askKind, kHours[c]));
					Hud("Asking the party...");
					logger::info("clock: asked the party to {} {} hours ({})", g_askKind, kHours[c], g_asking);
				}
			}
			if (g_ask && !g_boxOpen) {
				ShowBox(std::format("{} wants to {} for {} hours. Agree?", g_ask->who, g_ask->kind, g_ask->hours), { "Agree", "Not now" }, &g_answer);
			}
			if (const int a = g_answer.exchange(-1); a >= 0 && g_ask) {
				Send("restans", std::format("{} {}", g_ask->req, a == 1 ? "no" : "yes"));
				logger::info("clock: answered {}'s {} {} hours: {}", g_ask->who, g_ask->kind, g_ask->hours, a == 1 ? "no" : "yes");
				g_ask.reset();
			}
		}

		// Where each other player was over the last half minute (once a second), to tell whether we were with someone who fast travelled
		// (their newest pose is at the other end by the time we hear of it).
		struct Sample
		{
			SClock::time_point at;
			float              x, y;
		};
		std::map<std::uint16_t, std::deque<Sample>> g_history;
		SClock::time_point                          g_historyAt{};

		void RecordHistory(SClock::time_point a_now)
		{
			if (a_now - g_historyAt < 1s) {
				return;
			}
			g_historyAt = a_now;
			const auto myspace = replica::SpaceOf(RE::PlayerCharacter::GetSingleton());
			for (const auto& s : net::LastSeen()) {
				auto& h = g_history[s.id];
				if (s.space == myspace && s.age < 2.0) {
					h.push_back({ a_now, s.pos.x, s.pos.y });
				}
				while (!h.empty() && a_now - h.front().at > 40s) {
					h.pop_front();
				}
			}
		}

		// Were we within the follow range of that player some 6 s before a_heard (about when they set off)?
		bool WasNear(std::uint16_t a_id, RE::PlayerCharacter* a_p, SClock::time_point a_heard)
		{
			const auto it = g_history.find(a_id);
			if (it == g_history.end()) {
				return false;
			}
			const Sample* pick = nullptr;
			for (const auto& s : it->second) {
				if (s.at <= a_heard - 6s) {
					pick = &s;
				}
			}
			if (!pick) {
				return false;
			}
			const float dx = pick->x - a_p->GetPositionX(), dy = pick->y - a_p->GetPositionY();
			return sk::net::world::WithinFollowRange(true, std::sqrt(dx * dx + dy * dy), kTravelFollowRange);
		}

		// --- the party's jump, and a fast travel to follow --------------------------------------------------------------------

		void PartyTick(RE::PlayerCharacter* a_p, RE::Calendar* a_c, SClock::time_point a_now)
		{
			if (g_party.step == Party::Step::kFadingOut && a_now - g_party.at >= 550ms) {
				if (g_target.have) {
					const double was = LocalDays(a_c);
					logger::info("clock: snapping from day {:.4} (hour {:.2}) to the party's day {:.4} (hour {:.2}): {} game seconds (the party's jump, behind a fade)", was, a_c->gameHour->value,
						TargetNow(a_now), (TargetNow(a_now) - std::floor(TargetNow(a_now))) * 24.0, std::llround(std::abs(TargetNow(a_now) - was) * 86400.0));
					SetLocal(a_c, TargetNow(a_now));
					SetScale(a_c, g_target.scale);
					++g_snaps;
					g_state = "synced", g_pending = false, g_worst = 0.0;
				}
				g_party.step = Party::Step::kFadingIn, g_party.at = a_now;
			} else if (g_party.step == Party::Step::kFadingIn && a_now - g_party.at >= 300ms) {
				Fade(false);
				g_party.step = Party::Step::kIdle;
			}
			// Our own fast travel, told once we have settled: the server moves the party's clock once.
			if (g_travel.on && a_now - g_travel.at >= 2s && a_p->Is3DLoaded() && !Loading()) {
				g_travel.on = false;
				const auto place = PlaceNow(a_p);
				Send("travel", std::format("t{}-{} {:.3f} {:X} {:X} {:.0f} {:.0f} {:.0f}", net::MyId(), ++g_reqs, g_travel.hours, place.ws, place.cell, place.x, place.y, a_p->GetPositionZ()));
				logger::info("clock: fast travel of {:.2f} game hours told to the server", g_travel.hours);
			}
			// A party member's fast travel: we go too if we were with them and are in the space they went to.
			if (g_pull.step == Pull::Step::kFading) {
				auto*      body = avatars::BodyOf(g_pull.by);
				const auto place = PlaceNow(a_p);
				const bool sameSpace = place.ws && place.ws == g_pull.space;
				const bool nearby = WasNear(g_pull.by, a_p, g_pull.at);
				if (!body || !sameSpace || !nearby || !PlayerFree(a_p)) {
					logger::info("clock: #{}'s fast travel: not followed ({})", g_pull.by, !body ? "no body of theirs here" : !sameSpace ? "another space" : !nearby ? "we were not with them" : "busy");
					g_pull.step = Pull::Step::kIdle;
				} else {
					Hud(std::format("Following {}...", Name(g_pull.by)));
					Fade(true);
					g_pull.step = Pull::Step::kMoving, g_pull.at = a_now;
				}
			} else if (g_pull.step == Pull::Step::kMoving && a_now - g_pull.at >= 600ms) {
				if (auto* body = avatars::BodyOf(g_pull.by)) {
					Queue("ObjectReference.MoveTo", 0x14, { Form(body->GetFormID()), Float(-120.0f), Float(0.0f), Float(20.0f), Bool(false) });
				}
				g_pull.step = Pull::Step::kIdle;
				g_party.step = Party::Step::kFadingIn, g_party.at = a_now + 1200ms;  // (the fade in comes after the move)
			}
		}

		// --- sinks ---------------------------------------------------------------------------------------------------------

		struct TravelSink : RE::BSTEventSink<RE::TESFastTravelEndEvent>
		{
			RE::BSEventNotifyControl ProcessEvent(const RE::TESFastTravelEndEvent* a_e, RE::BSTEventSource<RE::TESFastTravelEndEvent>*) override
			{
				// (no game time passed: the engine also fires this for plain teleports; it is not a fast travel and the server would only pull the others after it)
				if (a_e && gates::Get().worldClock && net::MyId() && a_e->fastTravelEndHours > 0.0f) {
					g_travel.on = true, g_travel.hours = a_e->fastTravelEndHours, g_travel.at = SClock::now();
				}
				return RE::BSEventNotifyControl::kContinue;
			}
		} g_travelSink;
	}

	void Install()
	{
		if (!gates::Get().worldClock) {
			return;
		}
		if (auto* src = RE::ScriptEventSourceHolder::GetSingleton()) {
			src->AddEventSink<RE::TESFastTravelEndEvent>(&g_travelSink);
		}
		logger::info("clock: on ([Experimental] WorldClock=1)");
	}

	void OnGameLoaded()
	{
		g_snapWindowUntil = SClock::now() + kLoadWindow;
		g_pending = false;
		g_forced = false;
		g_set = 0.0;
		g_travel.on = false;
		g_menuWas = false;
		g_pull.step = Pull::Step::kIdle;
		g_party.step = Party::Step::kIdle;
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size();
		g_inbox.clear();
		g_newRun.Set();
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != kNs || !gates::Get().worldClock) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void Update()
	{
		if (!gates::Get().worldClock || !net::Enabled()) {
			return;
		}
		const auto now = SClock::now();
		Inbox(now);
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* cal = RE::Calendar::GetSingleton();
		auto* ui = RE::UI::GetSingleton();
		if (!net::MyId() || !player || !Ready(cal) || !ui || !player->Is3DLoaded() || !player->GetParentCell()) {
			return;
		}
		if (g_set == 0.0) {
			g_set = cal->timeScale->value;
			g_scaleSeen = g_set;
		}
		if (Loading()) {
			g_snapWindowUntil = (std::max)(g_snapWindowUntil, now + 3s);
		}
		RecordHistory(now);
		RestTick(player);
		PartyTick(player, cal, now);
		if (now >= g_nextState) {
			g_nextState = now + kStateEvery;
			const auto place = PlaceNow(player);
			const double days = LocalDays(cal);
			Send("state", std::format("{:.6f} {:.3f} {:X} {:X} {:X} {:.0f} {:.0f}", days, g_target.have ? g_target.scale : static_cast<double>(cal->timeScale->value), place.ws, place.cell,
				place.interior ? 0u : WeatherNow(), place.x, place.y));
		}
		if (now - g_lastTick >= kTickEvery) {
			g_lastTick = now;
			Tick(player, cal, now);
		}
		if (now - g_lastWeather >= 1s) {
			g_lastWeather = now;
			WeatherTick(player, now);
		}
	}

	std::string Json()
	{
		if (!gates::Get().worldClock) {
			return "null";
		}
		auto* cal = RE::Calendar::GetSingleton();
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!Ready(cal) || !player) {
			return "null";
		}
		const auto place = PlaceNow(player);
		const auto weather = place.interior ? 0u : WeatherNow();
		const long y = cal->gameYear ? std::lround(cal->gameYear->value) : 0, m = cal->gameMonth ? std::lround(cal->gameMonth->value) : 0, d = cal->gameDay ? std::lround(cal->gameDay->value) : 0;
		return std::format(
			"{{\"days\":{:.6f},\"hour\":{:.4f},\"daysPassed\":{:.6f},\"scale\":{:.3f},\"have\":{},\"target\":{:.6f},\"err\":{:.1f},\"state\":\"{}\",\"date\":[{},{},{}],\"dow\":{},\"midnights\":{},"
			"\"ws\":\"{:08X}\",\"interior\":{},\"weather\":\"{:08X}\",\"forced\":{},\"snaps\":{},\"corrections\":{},\"rests\":{},\"asks\":{}}}",
			LocalDays(cal), cal->gameHour->value, cal->gameDaysPassed->value, cal->timeScale->value, g_target.have ? "true" : "false", g_target.have ? TargetNow(SClock::now()) : 0.0, g_err, g_state, y, m, d,
			cal->GetDayOfWeek(), cal->midnightsPassed, place.ws, place.interior ? "true" : "false", weather, g_forced ? "true" : "false", g_snaps, g_corrections, g_rests, g_asks);
	}

	bool Dev(const std::string& a_args)
	{
		if (a_args.empty() || a_args == "summary") {
			logger::info("console: clock: {}", Json());
			return true;
		}
		if (a_args == "desync weather") {
			// A gym fixture: this game shows a weather the party does not have; the sync puts it back.
			auto* sky = RE::Sky::GetSingleton();
			auto* data = RE::TESDataHandler::GetSingleton();
			if (!sky || !sky->currentWeather || !data) {
				logger::info("console: clock: no sky");
				return true;
			}
			using F = RE::TESWeather::WeatherDataFlag;
			const bool curRain = sky->currentWeather->data.flags.any(F::kRainy, F::kSnow);
			for (auto* w : data->GetFormArray<RE::TESWeather>()) {
				if (w && w != sky->currentWeather && w->data.flags.any(F::kRainy, F::kSnow) != curRain && (w->GetFormID() >> 24) == 0) {
					sky->SetWeather(w, true, true);
					logger::info("console: clock: desync weather {:08X} -> {:08X} (the party's was {:08X})", sky->currentWeather->GetFormID(), w->GetFormID(), sky->currentWeather->GetFormID());
					return true;
				}
			}
			logger::info("console: clock: no other weather to show");
			return true;
		}
		logger::info("console: clock: unknown '{}'", a_args);
		return true;
	}
}
