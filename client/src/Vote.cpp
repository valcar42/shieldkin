#include "Vote.h"

#include "Avatars.h"
#include "ControlsRules.h"
#include "Gates.h"
#include "Net.h"
#include "Npcs.h"
#include "OnceById.h"
#include "Quests.h"
#include "SyncMarkRules.h"
#include "VoteHoldRules.h"
#include "sk/net/WorldWarp.h"

#include <atomic>
#include <chrono>
#include <cmath>
#include <map>
#include <set>
#include <mutex>
#include <sstream>

namespace shieldkin::vote
{
	namespace
	{
		std::mutex                             g_lock;
		// (WantsPause, read lock-free when the UI creates a message box: the UI may do that inside our own Show(), under g_lock)
		std::atomic<bool>                      g_wantsPause{ false };
		std::optional<sk::net::VoteOpen>       g_open;     // the round in progress
		std::vector<std::uint8_t>              g_ranking;  // mine so far
		bool                                   g_locked = false;
		// (r594, VoteDropDead) the open vote's standing with the server: net::Joins() when the server last said it (OnOpen, OnStatus), since
		// when the connection has been gone or back without the server saying it again, and since when its time has been out with no decision
		std::uint32_t                                         g_openJoins = 0;
		std::optional<std::chrono::steady_clock::time_point>  g_openUnconfirmed;
		std::optional<std::chrono::steady_clock::time_point>  g_openOverdue;
		float                                  g_seconds = 0.0f;
		std::chrono::steady_clock::time_point  g_secondsAt;
		std::size_t                            g_lockedCount = 0, g_voters = 0;
		bool                                   g_show = false;   // (re)open the box on the next frame
		bool                                   g_shown = false;  // our box is up
		RE::MessageBoxData*                    g_box = nullptr;  // ours, while it's in the engine's queue
		std::optional<sk::net::VoteResult>     g_result;
		int                                    g_lastNotice = -1;
		std::uint32_t                          g_proposed = 0;  // a party conversation's vote our click opened

		// The world's clock under the vote holds (WorldSeconds): started and ended as the server's messages arrive (any thread). Its
		// own lock, a leaf: Npcs.cpp reads it under its own lock, and OnModEvent sets it under g_lock.
		std::mutex                             g_worldLock;
		sk::net::WorldClock                    g_world;
		double                                 g_worldLast = 0.0;

		double SteadySecs()
		{
			return std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
		}

		// That vote's hold ends on the world's clock here. A slow hold's at its resume's arrival; the hard pause's once ApplyResume has
		// measured the NPCs (so a frame between the arrival and the measurement moves none of the server's).
		void ReleaseWorld(std::uint32_t a_id)
		{
			std::scoped_lock w(g_worldLock);
			const double     now = SteadySecs();
			const bool       was = g_world.Held();
			g_world.Release(a_id, now);
			if (was && !g_world.Held()) {
				logger::info("vote {}: the world's clock goes on here ({:.2f} s taken by the holds so far): the server's NPCs stood meanwhile", a_id, g_world.Lost(now));
			}
		}

		// The vote pause (server-rs/src/pause.rs; the campaign's vote_pause): while the party votes this game is paused. Our vote box
		// pauses it while we rank; once we have locked in (or before the box is up) a waiting box keeps it paused until the server's
		// resume. What moved meanwhile is measured: every loaded actor but the players, at the pause and at the resume.
		struct Pause
		{
			std::uint32_t                         id{};
			std::string                           mode;
			std::chrono::steady_clock::time_point at;
			std::map<RE::FormID, RE::NiPoint3>    npcs;  // where each was at the pause
			std::uint64_t                         driveFrame{};  // npcs::DriveFrames() at the pause's arrival
			bool                                  settled{};     // npcs re-taken once the replicas were written on the held clock
		};
		std::optional<Pause>                   g_pause;
		OnceById                               g_pausesSeen;   // (an event: applied once by its vote id; the id again minutes later is a new vote: a restarted server)
		OnceById                               g_resumesSeen;
		bool                                   g_wait = false;  // our waiting box is up (not the ballot)
		std::optional<std::uint32_t>           g_resumeDue;     // a resume to apply on the game thread
		bool                                   g_pauseDue = false;

		// The slow hold (server-rs/src/pause.rs `slow`; VoteSlow productionized by r760; the rules: VoteHoldRules.h): while the party votes this
		// game's world and its player's locomotion run at the server's factor (the engine's global time multiplier, the same one the
		// game's own slow time and the console's sgtm set), ramped in and out over the server's times; the screen dims slightly with it
		// (a vanilla imagespace modifier, [Vote] HoldDim); activate and attack are not offered (the server refuses them anyway). Head and
		// hand tracking are the headset's own and are never slowed; the vote's box and its laser stay real time (the UI's own clock).
		using Clock = std::chrono::steady_clock;
		struct SlowHold
		{
			voteslow::Slow                        s;
			Clock::time_point                     at;            // the ramp in began here
			float                                 from = 1.0f;   // the rate it ramped in from
			std::optional<Clock::time_point>      endAt;         // the resume came: the ramp out began here
			float                                 endFrom = 1.0f;
			std::map<RE::FormID, RE::NiPoint3>    npcs;          // the loaded NPCs at the start (moved how far by the end)
			RE::NiPoint3                          me{};          // our player at the start
			std::uint32_t                         cleared = 0;   // the control bits we turned off (and turn back on)
			bool                                  saidOn = false;
			float                                 slowest = 1.0f;  // the engine's multiplier at its lowest here (the gym's proof)
			float                                 farthest = 0.0f;  // our player's farthest from where it stood at the start, during the hold
			RE::ImageSpaceModifierInstanceForm*   dim = nullptr;   // the dim's instance (only touched while no load is up)
			float                                 dimDuration = -1.0f;  // the modifier's own duration, restored at the end
			std::uint32_t                         joins = 0;     // net::Joins() when the server last said it (a reconnection replays it if it still stands)
			std::optional<Clock::time_point>      unconfirmed;   // since the connection went or came back without the server saying it again
		};
		std::optional<SlowHold>                g_slow;
		std::optional<voteslow::Slow>          g_slowDue;       // a slow hold to start on the game thread
		std::optional<std::uint32_t>           g_slowEndDue;    // its resume
		std::map<std::uint32_t, std::chrono::steady_clock::time_point> g_slowsResumed;  // the server's resume came for these (a replayed `slow` for one is old)
		std::uint32_t                          g_slowsSession = 0;  // the session (net::Sessions()) g_slowsResumed's ids belong to
		std::atomic<bool>                      g_holding{ false };  // (Holding(): any thread, lock-free; the activation hooks read it)
		float                                  g_applied = 1.0f;    // the multiplier we last set
		// (r645) The server's time scale N (`shieldkin.speed scale "<N> <tick>"`, a gym FAST RUN; 1 = real time): the engine's multiplier is
		// N times the hold's rate, and N with no hold. Set by the server only (any thread); this game decides nothing.
		std::atomic<float>                     g_timeScale{ 1.0f };
		constexpr RE::FormID                   kDimImod = 0x000B7983;  // Skyrim.esm defaultDesaturateImod: saturation 0.7, brightness 0.6, contrast 0.9 at full strength; no blur, no radial blur, no tint

		// An option as the player reads it: a party conversation's line is "dlg:<server topic> <editor id>" (the topic's own words here)
		std::string Label(const std::string& a_option)
		{
			if (!a_option.starts_with("dlg:") || a_option.size() < 12) {
				return a_option;
			}
			const auto server = static_cast<std::uint32_t>(std::strtoul(a_option.substr(4, 8).c_str(), nullptr, 16));
			if (auto* t = RE::TESForm::LookupByID<RE::TESTopic>(quests::ToLocal(server)); t && t->GetFullName() && *t->GetFullName()) {
				return t->GetFullName();
			}
			const auto sp = a_option.find(' ');
			return sp != std::string::npos && sp + 1 < a_option.size() ? a_option.substr(sp + 1) : std::string("(a line)");
		}

		std::string JsonStr(const std::string& a_s)
		{
			std::string o = "\"";
			for (char c : a_s) {
				if (c == '"' || c == '\\') {
					o += '\\';
				}
				o += (static_cast<unsigned char>(c) < 0x20) ? ' ' : c;
			}
			return o + "\"";
		}

		float Left()
		{
			const float spent = std::chrono::duration<float>(std::chrono::steady_clock::now() - g_secondsAt).count();
			return (std::max)(0.0f, g_seconds - spent);
		}

		void SendBallot()
		{
			if (g_open) {
				net::SendReliable(sk::net::Encode(sk::net::VoteBallot{ g_open->id, g_ranking, g_locked }));
			}
		}

		// The buttons, in order: the options not yet ranked, then "Lock in" (once something is ranked)
		// and "Start over".
		std::vector<std::int32_t> Buttons()
		{
			std::vector<std::int32_t> b;
			for (auto c : g_open->candidates) {
				if (std::find(g_ranking.begin(), g_ranking.end(), c) == g_ranking.end()) {
					b.push_back(c);
				}
			}
			if (!g_ranking.empty()) {
				b.push_back(-1);  // lock in
			}
			b.push_back(-2);  // start over
			return b;
		}

		// Every loaded actor that is not a player (the NPCs the party sees), and where it stands.
		std::map<RE::FormID, RE::NiPoint3> NpcPlaces()
		{
			std::map<RE::FormID, RE::NiPoint3> out;
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* lists = RE::ProcessLists::GetSingleton();
			if (!player || !lists) {
				return out;
			}
			for (auto& h : lists->highActorHandles) {
				auto a = h.get();
				if (a && a.get() != player && a->Is3DLoaded() && !a->IsDead() && !avatars::IsBody(a.get())) {
					out[a->GetFormID()] = a->GetPosition();
				}
			}
			return out;
		}

		class Waiting : public RE::IMessageBoxCallback
		{
		public:
			void Run(std::uint8_t) override
			{
				std::scoped_lock l(g_lock);
				g_wait = false;
				g_box = nullptr;  // (pressed: shown again next frame while the pause lasts)
				g_shown = false;
			}
		};

		void ShowWait()
		{
			auto* box = RE::UIMessageDataFactory::Create<RE::MessageBoxData>();
			if (!box) {
				return;
			}
			std::string body = "The party is voting: the game is paused for everyone until it is decided.";
			if (g_open) {
				body = std::format("{}\n\n{:.0f} s left  ({} of {} locked in)\n\nThe game is paused for the party until it is decided.", g_open->question, Left(), g_lockedCount, g_voters);
			}
			box->bodyText = body.c_str();
			box->buttonText.push_back("Waiting for the party");
			box->callback = RE::make_smart<Waiting>();
			box->isCancellable = false;
			RE::MessageBoxMenu::QueueMessage(box);
			g_box = box;
			g_shown = true;
			g_wait = true;
		}

		class Clicked : public RE::IMessageBoxCallback
		{
		public:
			void Run(std::uint8_t a_button) override
			{
				std::scoped_lock l(g_lock);
				g_shown = false;
				g_box = nullptr;  // answered: the engine removes it
				if (!g_open || g_locked) {
					return;
				}
				const auto buttons = Buttons();
				const auto k = static_cast<std::size_t>(a_button);
				if (k >= buttons.size()) {
					return;
				}
				if (buttons[k] == -1) {
					g_locked = true;
				} else if (buttons[k] == -2) {
					g_ranking.clear();
				} else {
					g_ranking.push_back(static_cast<std::uint8_t>(buttons[k]));
				}
				SendBallot();
				g_show = !g_locked;
			}
		};

		void Show()
		{
			const auto& v = *g_open;
			std::string body = std::format("{}{}\n\n{:.0f} s left  ({} of {} locked in)\n", v.tiebreak ? "Tie-breaker: " : "", v.question, Left(), g_lockedCount, g_voters);
			if (g_ranking.empty()) {
				body += "\nPick your first choice.";
			} else {
				body += "\nYour ranking:";
				for (std::size_t k = 0; k < g_ranking.size(); ++k) {
					body += std::format("\n{}. {}", k + 1, Label(v.options[g_ranking[k]]));
				}
				body += "\n\nPick your next choice, or lock in.";
			}
			auto* box = RE::UIMessageDataFactory::Create<RE::MessageBoxData>();
			if (!box) {
				return;
			}
			box->bodyText = body.c_str();
			for (auto b : Buttons()) {
				box->buttonText.push_back(b == -1 ? "Lock in" : b == -2 ? "Start over" : Label(v.options[b]).c_str());
			}
			box->callback = RE::make_smart<Clicked>();
			box->isCancellable = false;
			box->verticalButtons = true;
			RE::MessageBoxMenu::QueueMessage(box);  // the engine's own message-box queue (as Debug.MessageBox uses)
			g_box = box;
			g_shown = true;
		}

		void Hide()
		{
			if (g_shown) {
				// A queued box stays until answered: take ours off the queue, then close the menu.
				if (g_box && RE::MessageBoxMenu::GetCurrentMessageBoxData() == g_box) {
					RE::MessageBoxMenu::RemoveMessageFromQueue(g_box);
				}
				RE::UIMessageQueue::GetSingleton()->AddMessage(RE::MessageBoxMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
				g_box = nullptr;
				g_shown = false;
				g_wait = false;
			}
		}

		bool SlowHere() { return g_slow.has_value() || g_slowDue.has_value(); }

		// The hold's vignette ([Vote] HoldVignette; docs/re/TIMEMULT.md "The comfort vignette"; the rules: VoteHoldRules.h VignetteRadius):
		// Skyrim VR's own comfort-mode pass (the object at ImageSpaceManager +0x1C8, drawn by 0x14132C530 from its one call at 0x1412D2225 in
		// the imagespace render) darkens each eye beyond radius sqrt2 + (fComfortModeSize - sqrt2) x its strength (+0x10). While the hold
		// wants a vignette, our call wrapper sets the size and the strength for that one draw and puts both back after it, so the player's
		// comfort settings and the engine's own ramp (driven by the player's movement) are untouched; the narrower of theirs and ours is drawn.
		// Engine-native: no texture, no mesh, no art asset; a full-screen pass in both eyes, fixed to the head by construction.
		constexpr std::uintptr_t kVignetteCall = 0x12D2225;  // call ComfortVignette::Render (VR 1.4.15)
		constexpr std::uintptr_t kVignetteDraw = 0x132C530;
		using VignetteDrawFn = std::int32_t (*)(std::uint8_t*, std::int32_t, std::int32_t);
		VignetteDrawFn            g_vignetteDraw = nullptr;
		RE::Setting*              g_comfortSize = nullptr;  // fComfortModeSize:VRComfort (the pass's size at strength 1)
		std::atomic<float>        g_vignetteRadius{ voteslow::kNoVignette };  // what the hold wants now (kNoVignette: none)
		std::atomic<std::uint32_t> g_vignetteDrawn{ 0 };   // draws with ours, since the hold began
		std::atomic<std::uint32_t> g_vignetteCalls{ 0 };   // the pass's calls, since the hold began (drawn or not)
		std::atomic<std::uint8_t>  g_vignetteEnabled{ 0xFF };  // the pass's own enabled flag (+0x08) at its last call

		std::int32_t VignetteThunk(std::uint8_t* a_pass, std::int32_t a_target, std::int32_t a_arg)
		{
			const float want = g_vignetteRadius.load(std::memory_order_relaxed);
			if (!a_pass || !g_comfortSize || want >= voteslow::kNoVignette - 1e-4f) {
				return g_vignetteDraw(a_pass, a_target, a_arg);
			}
			g_vignetteCalls.fetch_add(1, std::memory_order_relaxed);
			g_vignetteEnabled.store(a_pass[0x08], std::memory_order_relaxed);
			float&      strength = *reinterpret_cast<float*>(a_pass + 0x10);
			float&      size = g_comfortSize->data.f;
			const float was[2] = { strength, size };
			const auto  pass = voteslow::Vignette(size, strength, want);
			if (!pass.ours) {
				return g_vignetteDraw(a_pass, a_target, a_arg);
			}
			strength = pass.strength;
			size = pass.size;
			const auto r = g_vignetteDraw(a_pass, a_target, a_arg);
			strength = was[0];
			size = was[1];
			if (a_pass[0x08]) {
				g_vignetteDrawn.fetch_add(1, std::memory_order_relaxed);
			}
			return r;
		}

		bool CallsTo(std::uintptr_t a_site, std::uintptr_t a_target)
		{
			const auto at = REL::Relocation<std::uintptr_t>{ REL::Offset(a_site) }.address();
			const auto want = REL::Relocation<std::uintptr_t>{ REL::Offset(a_target) }.address();
			if (*reinterpret_cast<std::uint8_t*>(at) != 0xE8) {
				return false;
			}
			return at + 5 + *reinterpret_cast<std::int32_t*>(at + 1) == want;
		}

		// A `slow` to start: an event applied once by its vote id, except that one replayed after a reconnection (which ended it here)
		// starts it again; one the server has resumed is old (within 10 minutes and the same session: the id in a new session, or later, is a
		// restarted server's new vote: batch-1118-0820, the gym's fresh starts restart the server every few minutes).
		bool SlowFresh(std::uint32_t a_id)
		{
			const auto now = std::chrono::steady_clock::now();
			if (const auto session = net::Sessions(); session != g_slowsSession) {
				g_slowsResumed.clear();
				g_slowsSession = session;
			}
			if (g_slow && g_slow->s.id == a_id && !g_slow->endAt) {
				g_slow->joins = net::Joins();  // (said again after a reconnection: it still stands, carry on)
				g_slow->unconfirmed.reset();
				return false;
			}
			if (g_slowDue && g_slowDue->id == a_id) {
				return false;
			}
			const auto it = g_slowsResumed.find(a_id);
			if (it != g_slowsResumed.end() && now - it->second < std::chrono::minutes(10)) {
				return false;
			}
			std::erase_if(g_slowsResumed, [&](const auto& kv) { return now - kv.second > std::chrono::minutes(10); });
			return true;
		}

		void SetMultiplier(float a_rate)
		{
			a_rate *= g_timeScale.load(std::memory_order_relaxed);  // (r645: x 1 is exact)
			if (std::fabs(a_rate - g_applied) < 1e-4f) {
				return;
			}
			if (auto* timer = RE::BSTimer::GetSingleton()) {
				timer->SetGlobalTimeMultiplier(a_rate, true);  // (immediate: we ramp it ourselves, every frame)
				g_applied = a_rate;
			}
		}

		RE::TESImageSpaceModifier* DimImod()
		{
			static auto* m = RE::TESForm::LookupByID<RE::TESImageSpaceModifier>(kDimImod);
			return m;
		}

		bool Loading()
		{
			auto* ui = RE::UI::GetSingleton();
			return !ui || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME);
		}

		// The dim at a strength: started once (its duration held long, so it stays at its keyframes' start), its strength set every frame
		// while it fades; dropped (never touched) while a load is up, which may clear the modifiers, and started again after.
		void ApplyDim(SlowHold& a_h, float a_strength)
		{
			auto* imod = DimImod();
			if (!imod) {
				return;
			}
			if (Loading()) {
				a_h.dim = nullptr;
				return;
			}
			if (!a_h.dim && a_strength > 0.0f) {
				if (a_h.dimDuration < 0.0f) {
					a_h.dimDuration = imod->data.duration;
					imod->data.duration = 3600.0f;
				}
				a_h.dim = RE::ImageSpaceModifierInstanceForm::Trigger(imod, (std::max)(a_strength, 0.01f), nullptr);
			}
			if (a_h.dim) {
				a_h.dim->strength = (std::max)(a_strength, 0.0f);
			}
		}

		// (round 40, SyncMark) the capture run's picture marks: the dim at full strength for 0.12 s at every whole 15 s of the wall clock
		struct Mark
		{
			bool          on{};
			float         duration{ -1.0f };
			std::uint64_t shown{};
		} g_mark;

		void TickMark()
		{
			auto* imod = DimImod();
			if (!imod || !gates::Get().syncMark) {
				return;
			}
			const auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::system_clock::now().time_since_epoch()).count();
			const bool busy = g_slow.has_value() || Loading();
			const int  step = syncmark::Step(static_cast<std::int64_t>(ms), g_mark.on, busy);
			if (step == 1) {
				if (g_mark.duration < 0.0f) {
					g_mark.duration = imod->data.duration;
					imod->data.duration = 3600.0f;
				}
				if (auto* inst = RE::ImageSpaceModifierInstanceForm::Trigger(imod, syncmark::kStrength, nullptr)) {
					inst->strength = syncmark::kStrength;
				}
				g_mark.on = true;
				if (g_mark.shown++ < 3) {
					logger::info("vote: sync mark {} up at epoch ms {} (the capture's picture clock, SyncMarkRules.h)", syncmark::MarkAt(static_cast<std::int64_t>(ms)), static_cast<long long>(ms));
				}
			} else if (step == -1) {
				if (!g_slow.has_value()) {
					RE::ImageSpaceModifierInstanceForm::Stop(imod);  // (the slow hold's own dim is the same modifier: left to it)
					if (g_mark.duration >= 0.0f) {
						imod->data.duration = g_mark.duration;
						g_mark.duration = -1.0f;
					}
				}
				g_mark.on = false;
			}
		}

		void StopDim(SlowHold& a_h)
		{
			if (auto* imod = DimImod()) {
				if (a_h.dimDuration >= 0.0f || a_h.dim) {
					RE::ImageSpaceModifierInstanceForm::Stop(imod);
				}
				if (a_h.dimDuration >= 0.0f) {
					imod->data.duration = a_h.dimDuration;
				}
			}
			a_h.dim = nullptr;
			a_h.dimDuration = -1.0f;
		}

		constexpr std::uint32_t kHeldControls = static_cast<std::uint32_t>(RE::UserEvents::USER_EVENT_FLAG::kActivate) |
		                                        static_cast<std::uint32_t>(RE::UserEvents::USER_EVENT_FLAG::kFighting);

		// Activate and attack (fighting: melee, bow, spells, shouts) are not offered while the hold stands; moving, looking, sneaking and
		// the menus are. Only the bits that were on are turned off, and only those are turned back on.
		void HoldControls(SlowHold& a_h)
		{
			auto* cm = RE::ControlMap::GetSingleton();
			if (!cm) {
				return;
			}
			auto& en = cm->GetRuntimeData().enabledControls;
			a_h.cleared = en.underlying() & kHeldControls;
			if (gates::Get().holdsKeepStore) {
				// (r750) as the natives toggle: a Dialogue Menu's stored copy (the talker's own conversation is often open under the vote) takes
				// the hold too, and its give-back below, so the menu's close never puts back a hold that has ended (ControlsRules.h Hold)
				controls::HoldOn(cm->GetRuntimeData(), a_h.cleared, false, true);
			} else {
				en.reset(static_cast<RE::UserEvents::USER_EVENT_FLAG>(a_h.cleared));
			}
		}

		void ReleaseControls(SlowHold& a_h)
		{
			if (auto* cm = RE::ControlMap::GetSingleton(); cm && a_h.cleared) {
				if (gates::Get().holdsKeepStore) {
					controls::HoldOn(cm->GetRuntimeData(), a_h.cleared, true, true);  // (r750)
				} else {
					cm->GetRuntimeData().enabledControls.set(static_cast<RE::UserEvents::USER_EVENT_FLAG>(a_h.cleared));
				}
			}
			a_h.cleared = 0;
		}

		void StartSlow(const voteslow::Slow& a_s)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (g_slow) {
				// (a new vote while the last one's ramp out runs: from the rate it reached)
				ReleaseControls(*g_slow);
			}
			SlowHold h;
			h.s = a_s;
			h.at = Clock::now();
			h.from = g_applied;
			h.npcs = NpcPlaces();
			h.me = player ? player->GetPosition() : RE::NiPoint3{};
			h.joins = net::Joins();
			if (g_slow) {
				h.dim = g_slow->dim;
				h.dimDuration = g_slow->dimDuration;
			}
			HoldControls(h);
			g_slow = std::move(h);
			g_vignetteDrawn = 0;
			g_vignetteCalls = 0;
			g_vignetteEnabled = 0xFF;
			g_holding = true;
			logger::info("vote {}: slowed (factor {:.2f}, in {:.2f} s, out {:.2f} s, from sim tick {}): the party is voting; {} NPCs here; activate and attack held (controls 0x{:X})",
				a_s.id, a_s.factor, a_s.rampIn, a_s.rampOut, a_s.tick, g_slow->npcs.size(), g_slow->cleared);
			RE::SendHUDMessage::ShowHUDMessage("The party is voting: the world slows until it is decided");
		}

		void EndSlow(const char* a_why)
		{
			if (!g_slow || g_slow->endAt) {
				return;
			}
			const float secs = std::chrono::duration<float>(Clock::now() - g_slow->at).count();
			const float rate = voteslow::Ramp(g_slow->from, g_slow->s.factor, g_slow->s.rampIn, secs);
			g_slow->endAt = Clock::now();
			g_slow->endFrom = rate;
			g_holding = false;
			ReleaseControls(*g_slow);
			logger::info("vote {}: the hold ends ({}) after {:.1f} s: back to full speed over {:.2f} s", g_slow->s.id, a_why, secs, g_slow->s.rampOut);
		}

		// Every frame while a slow hold is here: the rate on its ramps, the engine's multiplier and the dim; the end once ramped out.
		void TickSlow()
		{
			if (!g_slow) {
				return;
			}
			auto&       h = *g_slow;
			const auto  now = Clock::now();
			const float scale = g_timeScale.load(std::memory_order_relaxed);  // (r645: the server's ramps are its game seconds)
			const float age = std::chrono::duration<float>(now - h.at).count() * scale;
			if (!h.endAt && (net::MyId() == 0 || net::Joins() != h.joins)) {
				if (!h.unconfirmed) {
					h.unconfirmed = now;  // (the server replays a hold that still stands to a game that comes back: pause.rs rejoin)
				}
			}
			if (!h.endAt && h.unconfirmed && now - *h.unconfirmed > std::chrono::seconds(5)) {
				EndSlow("the connection went and the server did not say it again");
			}
			if (!h.endAt && age > voteslow::kBackstopSecs) {
				EndSlow("no resume came: the game's backstop");
			}
			float rate = voteslow::Ramp(h.from, h.s.factor, h.s.rampIn, age);
			if (h.endAt) {
				rate = voteslow::Ramp(h.endFrom, 1.0f, h.s.rampOut, std::chrono::duration<float>(now - *h.endAt).count() * scale);
			}
			SetMultiplier(rate);
			const float engine = RE::BSTimer::QGlobalTimeMultiplier();
			h.slowest = (std::min)(h.slowest, engine);
			if (auto* pc = RE::PlayerCharacter::GetSingleton(); pc && !h.endAt) {
				h.farthest = (std::max)(h.farthest, h.me.GetDistance(pc->GetPosition()));
			}
			ApplyDim(h, voteslow::Dim(rate, h.s.factor, gates::Get().holdDim));
			g_vignetteRadius.store(voteslow::VignetteRadius(voteslow::Dim(rate, h.s.factor, gates::Get().holdVignette)), std::memory_order_relaxed);
			if (!h.saidOn && !h.endAt && age >= h.s.rampIn) {
				h.saidOn = true;
				logger::info("vote {}: slow hold on here: time x{:.2f} (the engine's multiplier {:.2f}), dim {:.2f}, vignette radius {:.2f} ({})", h.s.id, rate, engine,
					voteslow::Dim(rate, h.s.factor, gates::Get().holdDim), g_vignetteRadius.load(),
					g_vignetteDraw ? "the VR comfort pass" : "off: no hook");
			}
			if (h.endAt && rate >= 1.0f) {
				SetMultiplier(1.0f);
				StopDim(h);
				g_vignetteRadius.store(voteslow::kNoVignette, std::memory_order_relaxed);
				logger::info("vote {}: the vignette was drawn in {} of the comfort pass's {} calls during the hold (its enabled flag {}; [Vote] HoldVignette {:.2f})", h.s.id,
					g_vignetteDrawn.load(), g_vignetteCalls.load(), static_cast<int>(g_vignetteEnabled.load()), gates::Get().holdVignette);
				const auto  places = NpcPlaces();
				std::size_t moved = 0;
				float       most = 0.0f;
				for (const auto& [id, at] : h.npcs) {
					if (const auto it = places.find(id); it != places.end()) {
						const float d = at.GetDistance(it->second);
						most = (std::max)(most, d);
						moved += d > 1.0f ? 1 : 0;
					}
				}
				auto*       player = RE::PlayerCharacter::GetSingleton();
				const float walked = player ? h.me.GetDistance(player->GetPosition()) : 0.0f;
				logger::info("vote {}: back to full speed after {:.1f} s (time at its slowest x{:.2f}, now x{:.2f}); NPCs moved {} of {} (max {:.0f} units); our player moved up to {:.0f} units during it (ends {:.0f} from its start)",
					h.s.id, age, h.slowest, RE::BSTimer::QGlobalTimeMultiplier(), moved, h.npcs.size(), most, h.farthest, walked);
				g_slow.reset();
			}
		}

		void ApplyPause()
		{
			if (!g_pause || !g_pause->npcs.empty()) {
				return;
			}
			// (the guard first: the frames before the box is up, and between our ballot and the waiting box, run at the guard's rate)
			SetMultiplier(voteslow::HardPauseRate(true, SlowHere()));
			g_pause->npcs = NpcPlaces();
			logger::info("vote {}: paused ({}): the party is voting; {} NPCs here; the engine's time x{:.2f} under the boxes", g_pause->id, g_pause->mode,
				g_pause->npcs.size(), g_applied);
			RE::SendHUDMessage::ShowHUDMessage("The party is voting: the game is paused");
		}

		// The hold in effect (round 14; ragdoll.md "Blend and sync, round 14"): the world's clock stops at the pause's arrival, but the
		// snapshot above is taken in the frame the pause is applied, and the server's NPCs are written on the held clock only by the
		// replicas' next pass (Npcs.cpp, BufNow): one frame of their interpolation from where they were drawn to where the held clock
		// has them, after the snapshot. Under the box no frame runs again, so that frame was all a resume measured (party-talk,
		// batch-1123-1400 Freya: `NPCs moved 1 of 2 (max 1 units, 00013485)`; the trace: Delphine at (-928, 74) from the box to the
		// resume in every game, the same pose). The places are taken again once the replicas have been written on the held clock (a
		// whole pass after the arrival, voteslow::HoldInEffect), and that settle is logged; nothing moves after it.
		void SettlePause()
		{
			if (!g_pause || g_pause->settled || g_pause->npcs.empty()) {
				return;
			}
			const float age = std::chrono::duration<float>(std::chrono::steady_clock::now() - g_pause->at).count();
			if (!voteslow::HoldInEffect(npcs::DriveFrames() - g_pause->driveFrame, age)) {
				return;
			}
			const auto now = NpcPlaces();
			float      most = 0.0f;
			for (const auto& [id, at] : g_pause->npcs) {
				if (const auto it = now.find(id); it != now.end()) {
					most = (std::max)(most, at.GetDistance(it->second));
				}
			}
			logger::info("vote {}: the hold in effect here after {:.2f} s ({} replica passes): NPCs settled onto the held clock (max {:.1f} units); measured from here",
				g_pause->id, age, npcs::DriveFrames() - g_pause->driveFrame, most);
			g_pause->npcs = now;
			g_pause->settled = true;
		}

		void ApplyResume(std::uint32_t a_id)
		{
			if (!g_pause || g_pause->id != a_id) {
				return;
			}
			const auto now = NpcPlaces();
			std::size_t moved = 0;
			float       most = 0.0f;
			RE::FormID  mostId = 0;
			for (const auto& [id, at] : g_pause->npcs) {
				if (const auto it = now.find(id); it != now.end()) {
					const float d = at.GetDistance(it->second);
					if (d > most) {
						most = d, mostId = id;
					}
					if (d > 1.0f) {
						++moved;
					}
				}
			}
			const float secs = std::chrono::duration<float>(std::chrono::steady_clock::now() - g_pause->at).count();
			logger::info("vote {}: resumed after {:.1f} s; NPCs moved {} of {} (max {:.0f} units{})", a_id, secs, moved, g_pause->npcs.size(), most,
				moved ? std::format(", {:08X}", mostId) : std::string());
			g_pause.reset();
			if (!SlowHere()) {
				SetMultiplier(1.0f);  // (the hard pause's guard off: measured first)
			}
			if (g_wait) {
				Hide();
			}
		}
	}

	void InstallVignette()
	{
		if (!REL::Module::IsVR() || !(gates::Get().holdVignette > 0.0f)) {
			logger::info("vote: the hold's vignette off ({})", REL::Module::IsVR() ? "[Vote] HoldVignette=0" : "not VR");
			return;
		}
		if (!CallsTo(kVignetteCall, kVignetteDraw)) {
			logger::error("vote: the comfort vignette's draw is not the call it should be (another exe or a mod's hook there): the hold has no vignette");
			return;
		}
		if (auto* prefs = RE::INIPrefSettingCollection::GetSingleton()) {
			g_comfortSize = prefs->GetSetting("fComfortModeSize:VRComfort");
		}
		if (!g_comfortSize) {
			if (auto* ini = RE::INISettingCollection::GetSingleton()) {
				g_comfortSize = ini->GetSetting("fComfortModeSize:VRComfort");
			}
		}
		if (!g_comfortSize) {
			logger::error("vote: fComfortModeSize:VRComfort not found: the hold has no vignette");
			return;
		}
		static SKSE::Trampoline tramp{ "vote-vignette" };
		tramp.create(16);
		g_vignetteDraw = reinterpret_cast<VignetteDrawFn>(tramp.write_call<5>(REL::Relocation<std::uintptr_t>{ REL::Offset(kVignetteCall) }.address(), &VignetteThunk));
		logger::info("vote: the hold's vignette hooked (the VR comfort pass; [Vote] HoldVignette {:.2f} -> radius {:.2f}, none at {:.2f}; the player's comfort size {:.2f})",
			gates::Get().holdVignette, voteslow::VignetteRadius(gates::Get().holdVignette), voteslow::kNoVignette, g_comfortSize->data.f);
	}

	double WorldSeconds(double a_steadySecs)
	{
		std::scoped_lock w(g_worldLock);
		g_worldLast = (std::max)(g_worldLast, g_world.Now(a_steadySecs));  // (non-decreasing for the buffers, whatever the callers' order)
		return g_worldLast;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns == "shieldkin.speed" && a_event.name == "scale") {
			// (r645) the server's time scale (server-rs main.rs time_scale_msgs; sent on every join, only when it is not 1): the engine's
			// multiplier follows it (Update) and so does this game's estimate of the server's clock
			std::istringstream in(a_event.payload);
			double             n = 1.0;
			in >> n;
			n = (n >= 1.0 && n <= 8.0) ? n : 1.0;
			g_timeScale.store(static_cast<float>(n), std::memory_order_relaxed);
			net::SetServerTimeScale(n);
			logger::info("time scale: x{:.2f} from the server (a gym FAST RUN): the engine's time multiplier and this game's server clock follow it", n);
			return;
		}
		if (a_event.ns != "shieldkin.vote") {
			return;
		}
		std::istringstream in(a_event.payload);
		std::uint32_t      id = 0;
		std::string        rest;
		in >> id >> rest;
		{
			std::scoped_lock l(g_lock);
			if (a_event.name == "pause" && id && g_pausesSeen.First(id, std::chrono::steady_clock::now(), net::Sessions())) {
				g_pause = Pause{ id, rest, std::chrono::steady_clock::now(), {}, npcs::DriveFrames() };
				g_pauseDue = true;
				g_wantsPause = true;
				if (rest == "all") {  // (the server holds its world under `all`; under `nearby` it runs)
					std::scoped_lock w(g_worldLock);
					g_world.Hold(id, SteadySecs(), 0.0, 0.0, 0.0);
				}
			} else if (a_event.name == "slow" && id && SlowFresh(id)) {
				const auto s = voteslow::ParseSlow(a_event.payload);
				if (!s) {
					return;
				}
				{
					std::scoped_lock w(g_worldLock);  // (the server's world runs at the factor however this game shows the hold)
					const double n = g_timeScale.load(std::memory_order_relaxed);  // (r645: the ramps in this game's real seconds)
					g_world.Hold(id, SteadySecs(), s->factor, s->rampIn / n, s->rampOut / n);
				}
				// (r760: [Experimental] VoteSlow productionized; its off path, the slow hold shown as the old hard pause, is gone)
				g_slowDue = *s;
				g_holding = true;  // (from now: an activation in this frame is not offered either)
			} else if (a_event.name == "resume" && id && g_resumesSeen.First(id, std::chrono::steady_clock::now(), net::Sessions())) {
				if ((g_slow && g_slow->s.id == id) || (g_slowDue && g_slowDue->id == id)) {
					ReleaseWorld(id);
					g_slowEndDue = id;
					g_slowsResumed[id] = std::chrono::steady_clock::now();
				} else {
					g_resumeDue = id;  // (the hard pause's world clock goes on once ApplyResume has measured: Update)
				}
			} else {
				return;
			}
		}
		// (a paused game runs no per-frame update: the UI task queue does)
		if (auto* tasks = SKSE::GetTaskInterface()) {
			tasks->AddUITask([] { Update(); });
		}
	}

	void OnOpen(sk::net::VoteOpen a_vote)
	{
		std::scoped_lock l(g_lock);
		g_wantsPause = voteslow::BoxPauses(g_pause.has_value() || g_pauseDue, true, SlowHere());
		logger::info("vote {}: {}{} ({} options, {:.0f} s)", a_vote.id, a_vote.tiebreak ? "tie-breaker: " : "", a_vote.question, a_vote.candidates.size(), a_vote.seconds);
		g_seconds = a_vote.seconds;
		g_secondsAt = std::chrono::steady_clock::now();
		const bool same = g_open && g_open->id == a_vote.id;
		g_open = std::move(a_vote);
		g_ranking.clear();
		if (!same && g_proposed == g_open->id) {
			g_ranking.push_back(0);  // (our click: the server has it as our first choice)
		}
		g_locked = false;
		g_lockedCount = 0;
		g_show = true;
		g_lastNotice = -1;
		g_openJoins = net::Joins();
		g_openUnconfirmed.reset();
		g_openOverdue.reset();
	}

	void OnStatus(sk::net::VoteStatus a_status)
	{
		std::scoped_lock l(g_lock);
		if (g_open && g_open->id == a_status.id) {
			g_seconds = a_status.seconds;
			g_secondsAt = std::chrono::steady_clock::now();
			g_lockedCount = a_status.locked.size();
			g_voters = a_status.voters;
			g_openJoins = net::Joins();  // (the server stands behind it)
			g_openUnconfirmed.reset();
		}
	}

	void OnResult(sk::net::VoteResult a_result)
	{
		{
			std::scoped_lock l(g_lock);
			g_result = std::move(a_result);
		}
		// Our box pauses the game (and the per-frame update with it): close it from the UI task queue.
		if (auto* tasks = SKSE::GetTaskInterface()) {
			tasks->AddUITask([] { Update(); });
		}
	}

	void Proposed(std::uint32_t a_id)
	{
		std::scoped_lock l(g_lock);
		g_proposed = a_id;
		if (g_open && g_open->id == a_id && g_ranking.empty()) {
			g_ranking.push_back(0);
		}
	}

	bool Cast(const std::vector<std::uint8_t>& a_ranking, bool a_lock)
	{
		std::scoped_lock l(g_lock);
		if (!g_open || g_locked) {
			logger::info("vote: gym ballot ignored ({})", g_open ? "locked in already" : "no vote open");
			return false;
		}
		g_ranking.clear();
		for (auto o : a_ranking) {
			if (std::find(g_open->candidates.begin(), g_open->candidates.end(), o) != g_open->candidates.end() &&
				std::find(g_ranking.begin(), g_ranking.end(), o) == g_ranking.end()) {
				g_ranking.push_back(o);
			}
		}
		g_locked = a_lock && !g_ranking.empty();
		SendBallot();
		logger::info("vote {}: gym ballot {} option(s){}", g_open->id, g_ranking.size(), g_locked ? ", locked in" : "");
		if (g_locked) {
			if (auto* tasks = SKSE::GetTaskInterface()) {
				tasks->AddUITask([] {
					std::scoped_lock l2(g_lock);
					Hide();
				});
			}
		}
		return true;
	}

	std::string Json()
	{
		std::scoped_lock l(g_lock);
		if (!g_open) {
			return "null";
		}
		std::string opts, cands, rank;
		for (const auto& o : g_open->options) {
			opts += (opts.empty() ? "" : ",") + JsonStr(o);
		}
		for (auto c : g_open->candidates) {
			cands += std::format("{}{}", cands.empty() ? "" : ",", c);
		}
		for (auto r : g_ranking) {
			rank += std::format("{}{}", rank.empty() ? "" : ",", r);
		}
		return std::format("{{\"id\":{},\"tiebreak\":{},\"options\":[{}],\"candidates\":[{}],\"ranking\":[{}],\"locked\":{},\"left\":{:.1f}}}", g_open->id,
			g_open->tiebreak ? 1 : 0, opts, cands, rank, g_locked ? 1 : 0, Left());
	}

	bool WantsPause() { return g_wantsPause.load(); }

	bool Holding() { return g_holding.load(); }

	void NotOffered(const char* a_what)
	{
		// (said at most every 2 s per kind: one kind's line must not hide another's, batch-1118-1130: the swing's line hid the use's)
		static std::mutex                                s_lock;
		static std::map<std::string, Clock::time_point> s_said;
		bool                                             say = false;
		{
			std::scoped_lock l(s_lock);
			auto&            t = s_said[a_what ? a_what : ""];
			if (Clock::now() - t > std::chrono::seconds(2)) {
				t = Clock::now();
				say = true;
			}
		}
		if (say) {
			logger::info("vote: {} not offered: the party is voting (slow hold)", a_what);
			RE::SendHUDMessage::ShowHUDMessage("The party is voting");
		}
	}

	void Update()
	{
		std::scoped_lock l(g_lock);
		struct Recompute  // (on every way out, before the lock goes)
		{
			~Recompute() { g_wantsPause = voteslow::BoxPauses(g_pause.has_value() || g_pauseDue, g_open.has_value(), SlowHere()); }
		} recompute;
		if (g_slowDue) {
			const auto s = *g_slowDue;
			g_slowDue.reset();
			StartSlow(s);
		}
		if (g_slowEndDue) {
			g_slowEndDue.reset();
			EndSlow("the party decided");
		}
		TickSlow();
		if (g_timeScale.load(std::memory_order_relaxed) != 1.0f && net::MyId() == 0 && !g_slow && !g_pause) {
			g_timeScale.store(1.0f, std::memory_order_relaxed);  // (r645) no server: real time (a server at N says so again on the join)
			SetMultiplier(1.0f);
			logger::info("time scale: back to x1 (the connection went)");
		}
		if (const float n = g_timeScale.load(std::memory_order_relaxed); n != 1.0f && !g_slow && !g_pause && !g_pauseDue) {
			// (r645) no hold: the server's time scale, re-applied if anything (a menu, a kill camera) set the engine's own
			if (std::fabs(RE::BSTimer::QGlobalTimeMultiplier() - n) > 1e-4f) {
				g_applied = -1.0f;
			}
			SetMultiplier(1.0f);
		}
		TickMark();
		if (g_pauseDue) {
			g_pauseDue = false;
			ApplyPause();
		}
		SettlePause();
		if (g_resumeDue) {
			const auto id = *g_resumeDue;
			g_resumeDue.reset();
			ApplyResume(id);
			ReleaseWorld(id);
		}
		if (g_pause && !g_shown && !(g_open && !g_locked) && !g_result && !RE::UI::GetSingleton()->IsMenuOpen(RE::MessageBoxMenu::MENU_NAME)) {
			ShowWait();  // the party is still voting: this game stays paused (our ballot is in, or the box is not up yet)
		}
		if (g_result) {
			const bool        named = g_open && g_result->option < g_open->options.size();
			const std::string name = named ? Label(g_open->options[g_result->option]) : "?";
			logger::info("vote {}: decided {} ({})", g_result->id, name, g_result->summary);
			Hide();
			RE::SendHUDMessage::ShowHUDMessage((named ? std::format("The party chose: {}{}", name, g_result->byDice ? " (the dice decided)" : "") : g_result->summary).c_str());
			g_open.reset();
			g_result.reset();
			return;
		}
		if (!g_open) {
			return;
		}
		if (gates::Get().voteDropDead) {
			// (r594) A vote the server no longer stands behind gets no decision: it is dropped here. Leg 08 on build 412 (batch-1211-0239):
			// vote 1073741832 was open when the gym restarted the server for the next scene; the slow hold ended after 5 s ("the connection
			// went and the server did not say it again") but the vote stayed open in every game for the rest of the launch. The same holds
			// for a host that restarts mid-vote in a real session. A vote the server still holds is said again to a game that comes back
			// (OnOpen / OnStatus refresh g_openJoins), so only a dead one is dropped.
			const auto now = std::chrono::steady_clock::now();
			if (net::MyId() == 0 || net::Joins() != g_openJoins) {
				if (!g_openUnconfirmed) {
					g_openUnconfirmed = now;
				}
			} else {
				g_openUnconfirmed.reset();
			}
			if (Left() <= 0.0f) {
				if (!g_openOverdue) {
					g_openOverdue = now;
				}
			} else {
				g_openOverdue.reset();
			}
			const bool gone = g_openUnconfirmed && now - *g_openUnconfirmed > std::chrono::seconds(5);
			const bool late = g_openOverdue && now - *g_openOverdue > std::chrono::seconds(30);
			if (gone || late) {
				logger::info("vote {}: dropped here ({}): no decision will come for it", g_open->id,
					gone ? "the connection went and the server did not say it again" : "its time ran out 30 s ago with no decision");
				Hide();
				g_open.reset();
				g_ranking.clear();
				g_locked = false;
				g_openUnconfirmed.reset();
				g_openOverdue.reset();
				return;
			}
		}
		const int left = static_cast<int>(Left());
		if (left % 10 == 0 && left != g_lastNotice && left > 0) {  // the countdown on the HUD too
			g_lastNotice = left;
			RE::SendHUDMessage::ShowHUDMessage(std::format("Vote: {} s left ({} of {} locked in)", left, g_lockedCount, g_voters).c_str());
		}
		if (g_show && !g_locked && g_wait) {
			Hide();  // (the waiting box gives way to the ballot)
			return;
		}
		if (g_show && !g_locked && !RE::UI::GetSingleton()->IsMenuOpen(RE::MessageBoxMenu::MENU_NAME)) {
			g_show = false;
			Show();
		}
	}
}
