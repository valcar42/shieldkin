#include "Talk.h"

#include "Avatars.h"
#include "ControlsRules.h"
#include "Coop.h"
#include "Eyes.h"
#include "Gates.h"
#include "Net.h"
#include "NewRun.h"
#include "Npcs.h"
#include "PuppetRules.h"
#include "Quests.h"
#include "ServerMadeRules.h"
#include "Spawns.h"
#include "StatePipe.h"

#include <cmath>
#include "TalkWire.h"
#include "Vote.h"

#include <algorithm>
#include <array>
#include <chrono>
#include <cstring>
#include <ctime>
#include <deque>
#include <format>
#include <map>
#include <mutex>
#include <optional>
#include <atomic>
#include <set>

// Server-decided dialogue, the game's side (docs/re/AI.md 14.10; the server: server-rs/src/talk.rs; the rules: sk-sim ai/dialogue.rs).
// The server picks the greeting, the menu and every line and runs the lines' fragments in its Papyrus VM; this game shows what it is
// told in the vanilla dialogue UI and never chooses a line:
//   - Talking to a person (TESNPC::Activate) is held back and `talk` sent; the engine's Activate runs once the server's menu (or its
//     lone greeting) is here, so the conversation opens on what the server decided.
//   - The engine's info picker (TESTopic::sub_14038FB30, SE 25017) is taken over at all eight of its calls: for a speaker in a
//     conversation the server told us about, a topic gives the info the server named for it (a line it sent, or its menu's entry)
//     and nothing otherwise. So the greeting, the menu, the line a chosen topic says and the Invisible Continue lines are the server's.
//   - A topic clicked in the menu (the TopicClicked callback's call of MenuTopicManager::SelectResponseAt) sends `choose`; the line said is the menu's info.
//   - A line of another player's conversation is said here by the NPC (Papyrus ObjectReference.Say, the picker giving the server's info).
//   - The TopicInfo event that runs a line's Begin/End fragment in this game's VM (SE 25075 -> SE 25138 / SE 25132) is dropped for the
//     server's lines, in every game, the world host's included: the server ran them, once.
// Party conversations (server --party-talk; server-rs/src/talk.rs): the menu marks the lines the party votes on (:v). Our click on one
// is held back from the engine (nothing is said here) and sent as `choose`; the server puts it to the party's vote (Vote.cpp's box on
// every participant's screen, our click our first choice) and answers `voting`. When the party's line comes back, this game selects
// it in its own open menu (the TopicClicked callback, as a click), so the engine says it here once; the other games say it as any
// line of another player's conversation.
// The read-along (design, 2026-11-07): a participant who is not the talker is sent the same live menu each step; it is shown on this
// screen (the NPC, who is talking, and the lines with the party's marked) and is read-only here: only the talker picks, and a line the
// party votes on comes back as the vote. Every menu, ours or read along, is logged once per step ("talk: menu conversation ...").
// Requests carry this player's pid and a sequence number; one with no answer is sent again with the same number (the server answers a
// repeat with its first answer and runs nothing twice), and lines are applied once by (conversation, step).

namespace shieldkin::talk
{
	namespace
	{
		using Clock = std::chrono::steady_clock;
		using ActivateFn = bool (*)(RE::TESForm*, RE::TESObjectREFR*, RE::TESObjectREFR*, std::uint8_t, RE::TESBoundObject*, std::int32_t);

		constexpr std::string_view kNs = "shieldkin.dlg";
		constexpr std::array kResend{ std::chrono::milliseconds(400), std::chrono::milliseconds(900), std::chrono::milliseconds(1500) };
		constexpr auto kGiveUp = std::chrono::milliseconds(2200);
		constexpr auto kMenuWait = std::chrono::seconds(6);   // an opened conversation whose menu never showed is left (bye)
		constexpr auto kSayKeep = std::chrono::seconds(15);   // a line said here for another player's conversation: the picker's answer this long
		// (r598, GreetTakesPlayer) a forced greet the server started with our player: the open tried again this often, a menu not up this
		// long after the first try is left (the server's own unopened bound, talk.rs tick_unopened, is 20 s), and the player's controls
		// never held longer than this
		constexpr auto kGreetRetry = std::chrono::milliseconds(1500);
		constexpr auto kGreetWait = std::chrono::seconds(20);
		constexpr auto kGreetHoldMax = std::chrono::seconds(25);
		constexpr std::uint32_t kGreetHeld = static_cast<std::uint32_t>(RE::UserEvents::USER_EVENT_FLAG::kMovement) |
		                                     static_cast<std::uint32_t>(RE::UserEvents::USER_EVENT_FLAG::kJumping);

		// SkyrimVR.exe 1.4.15, offsets from the image base (Ghidra, docs/re/AI.md 14): each a 5-byte CALL, checked before it is hooked.
		constexpr std::array<std::uintptr_t, 8> kPickCalls{
			0x39F275,  // SE 25014 TESTopic::sub_14038F9A0 (a line said: Say, SelectResponseAt)
			0x39F394,  // SE 25016
			0x35F0B6,  // SE 23866
			0x297D74,  // SE 19117 the greeting (TESNPC::Activate, SetDialogueWithPlayer)
			0x576630,  // SE 34459 the blocking branch
			0x577665,  // SE 34476 MenuTopicManager::StartGreeting
			0x39F366,  // SE 25015
			0x5D8BAC,  // SE 36222 Character::sub_1405D04F0
		};
		// The TopicClicked callback (0x8A1A50) -> MenuTopicManager::SelectResponseAt (0x574BF0), its only caller. Not SelectResponseAt's own call of SE 25014 (+0x574CB3), the
		// hook this was: that branch runs only when the speaker is not a Character (a talking activator), so no conversation with a person ever sent `choose` and no line's
		// fragment ever ran: every `dlg:` of 31 gym batches is talking, line, menu, end.
		constexpr std::uintptr_t kSelectCall = 0x8A1ABA;
		constexpr std::uintptr_t kEventDirectCall = 0x3A275C;  // SE 25075 -> SE 25138 (the TopicInfo event, sent)
		constexpr std::uintptr_t kEventQueuedCall = 0x3A283D;  // SE 25075 -> SE 25132 (the TopicInfo event, queued)
		constexpr std::uintptr_t kPapyrusSay = 0x9D1470;       // SE 55689 papyrus ObjectReference.Say
		// SE 34476 (0x5775E0): the menu's add of one topic (manager, topic, exclusion list, flag) -> the new entry or none. Every add the engine
		// makes goes through it (SelectNextTopicInfo's choices, RefreshBranches' branches: FUN_140577560 calls it with the manager singleton,
		// the topic, a list and 0); it asks the picker (+0x577665, hooked: our conversation gives the server's line) and drops a topic with
		// no line. Checked by its first six bytes (MOV RAX,RSP; PUSH RBP; PUSH RSI; PUSH RDI) before it is ever called.
		constexpr std::uintptr_t kAddTopic = 0x5775E0;
		constexpr std::array<std::uint8_t, 6> kAddTopicHead{ 0x48, 0x8B, 0xC4, 0x55, 0x56, 0x57 };
		constexpr std::size_t    kActivateSlot = 0x37;          // TESForm::Activate (Arbitration.cpp checks the same slot)
		// (r740, [Experimental] TalkSeatedPuppet) SetDialogueWithPlayer (Actor vfunc 0x41, +0x5D8340; TESNPC::Activate's open, MenuTopicManager's
		// goodbye +0x576C80 with false) asks whether the speaker's furniture must be left to talk: its call of TESFurniture's "Must Exit to Talk"
		// (+0x22B1A0, furnFlags & 1 << 27; this its only caller), the base in RCX. Must-exit, and the speaker seated or asleep in it: the get-up
		// (vfunc 0x700, +0x5F4C50) and the conversation queued until it is out of the seat (+0x665E30), no menu meanwhile and, at the end, no
		// cleanup. A puppet never gets up (restrained, life state 6: the get-up returns before its package; its seat the authority's), so no menu
		// ever showed (PuppetRules.h MustExitAnswer). The call is checked as a CALL to +0x22B1A0, and Character's slot 0x41 as +0x5D8340, before
		// either is hooked.
		constexpr std::uintptr_t kMustExitCall = 0x5D84B2;
		constexpr std::uintptr_t kMustExit = 0x22B1A0;
		constexpr std::uintptr_t kSetDlg = 0x5D8340;
		constexpr std::size_t    kSetDlgSlot = 0x41;

		// SE 25017 (topic, out flag, speaker, target, a5, a6, a7) -> info
		using Pick_t = RE::TESTopicInfo* (*)(RE::TESTopic*, std::uint8_t*, RE::TESObjectREFR*, RE::TESObjectREFR*, bool, void*, void*);
		// MenuTopicManager::SelectResponseAt (manager, line index) -> a line was selected
		using SelectAt_t = bool (*)(RE::MenuTopicManager*, std::int32_t);
		// SE 25138 (holder, info form id, &speaker, type, &callback)
		using EventDirect_t = void (*)(void*, std::uint32_t, void*, std::uint32_t, void*);
		// SE 25132 (source, &event): the event is { callback*, speaker*, info form id (+0x10), type (+0x14) }
		using EventQueued_t = std::uint64_t (*)(void*, void*);
		// SE 55689 (vm, stack id, self, topic, speak as, in the player's head)
		using Say_t = void (*)(void*, std::uint32_t, RE::TESObjectREFR*, RE::TESTopic*, RE::Actor*, bool);

		using AddTopic_t = void* (*)(RE::MenuTopicManager*, RE::TESTopic*, void*, bool);
		AddTopic_t    g_addTopic{};   // (none: the add's bytes are not what they should be; the party's line not on our menu is then said by the NPC)
		// +0x22B1A0 (the furniture's base) -> must it be left to talk; Character::SetDialogueWithPlayer (r740, TalkSeatedPuppet; none: not hooked)
		using MustExit_t = bool (*)(RE::TESBoundObject*);
		using SetDlg_t = bool (*)(RE::Actor*, bool, bool, RE::TESTopicInfo*);
		MustExit_t    g_mustExit{};
		SetDlg_t      g_setDlg{};
		Pick_t        g_pick{};
		SelectAt_t    g_selectAt{};
		EventDirect_t g_eventDirect{};
		EventQueued_t g_eventQueued{};
		ActivateFn    g_activate{};

		struct Held  // our Activate, held until the server answers
		{
			std::uint32_t seq{};
			RE::FormID    self{}, target{}, object{};
			std::uint8_t  arg3{};
			std::int32_t  count{};
		};

		struct Request
		{
			std::uint32_t seq{};
			std::string   name, payload;
			Clock::time_point since;
			std::size_t   sends{ 1 };
		};

		struct Conv  // a conversation the server told us about
		{
			std::uint32_t id{};
			RE::FormID    npc{};  // local
			std::uint16_t holder{};
			std::map<RE::FormID, RE::FormID> lines;  // local topic -> local info: the lines the server sent, newest per topic
			std::map<RE::FormID, RE::FormID> menu;   // local topic -> local info: the newest menu
			std::set<RE::FormID> votes;              // local topics of the menu that a party votes on (:v)
			bool          voting{};                  // our choice is with the party's vote: the menu waits
			std::uint32_t menuStep{};
			bool          hasMenu{};
			std::set<std::uint32_t> steps;  // lines applied
			bool          opened{}, seen{}, ended{}, chose{};
			// (mq-run round 301, TalkStageFirst) started by the server (a forced greet: no Activate of ours); its open waits for the
			// server's stage of its topics' quests here (since stageWait), once (stageChecked); picked: the player chose a line in it
			bool          serverStarted{}, stageChecked{}, picked{};
			std::optional<Clock::time_point> stageWait;
			Clock::time_point openedAt;
			std::optional<Clock::time_point> poseWait;  // granted, the engine's Activate waiting on the person's pose since (PuppetRules.h)
			std::optional<Clock::time_point> grantedAt;  // ours, granted (talking) and not opened yet, since: bounded (puppet::GrantedRule)
			std::uint32_t heldSeq{};  // the seq of our held activation this conversation was granted on (0: none; puppet::EndClearsHeld)
			std::optional<std::uint32_t> shownStep;  // the menu step logged (and read along) last
			// (mq-run round 200, diagnosis only) the topics the engine asked the picker for this speaker between our Activate and the
			// menu (topic -> the info answered, 0 none): logged with the bye when no menu showed. None asked: the engine's Activate
			// refused before any dialogue pick (the person's state); the opening topic answered 0: the pick refused it.
			std::vector<std::pair<RE::FormID, RE::FormID>> asked;
		};

		struct Said  // a line said here for another player's conversation (the engine picks it when the say runs, a frame or more later)
		{
			RE::FormID        info{};
			Clock::time_point until;
		};

		std::recursive_mutex          g_lock;  // recursive: held around engine calls whose hooks read it on the same thread
		std::deque<sk::net::ModEvent> g_inbox;
		newrun::Owed g_newRun;  // (under g_lock; r1097)
		std::vector<Request>          g_requests;
		std::optional<Held>           g_held;
		std::map<std::uint32_t, Conv> g_convs;  // by conversation id
		std::map<std::pair<RE::FormID, RE::FormID>, Said> g_said;  // (npc, topic), local
		std::set<RE::FormID>          g_serverInfos;  // the server's lines: their fragments are not run here
		std::uint32_t                 g_seq{};
		bool                          g_installed{}, g_ready{}, g_bypass{};
		RE::FormID                    g_replay{};  // the party's line, being selected in our menu (no `choose` for it)
		// The party's line waits to be selected in our menu until the vote's message box has gone (Vote.cpp queues its close on the UI
		// queue when the result comes; the line arrives the same moment). Selected under the box, the engine said it and never built the
		// next list: every party conversation's second pick found the old line ("not on the server's menu"; batch-1109-0040 Bjorn at
		// Esbern's door, batch-1109-0709 the host at Arngeir). A few seconds after, the engine's list is logged against the server's menu.
		struct Replay
		{
			std::uint32_t     conv{};
			RE::FormID        topic{}, info{};
			Clock::time_point since, sentAt;
			bool              sent{};
		};
		std::optional<Replay>         g_pending;
		constexpr auto                kReplayWait = std::chrono::seconds(4);  // the box this long at most, then selected anyway
		constexpr auto                kReplayLook = std::chrono::seconds(4);  // the engine's list looked at this long after
		SKSE::Trampoline              g_tramp{ "shieldkin-talk" };
		struct
		{
			unsigned asked{}, opened{}, busy{}, refused{}, lines{}, said{}, chosen{}, dropped{}, resent{}, gaveUp{}, scriptRan{};
		} g_n;

		std::string Pid()
		{
			static std::string pid = coop::Pid();
			return pid;
		}

		void Send(std::string_view a_name, const std::string& a_payload)
		{
			sk::net::ModEvent m{ net::MyId(), sk::net::kBroadcast, std::string(kNs), std::string(a_name), a_payload };
			net::SendReliable(sk::net::Encode(m));
		}

		void Ask(std::string_view a_name, std::string a_payload, std::uint32_t a_seq)
		{
			Send(a_name, a_payload);
			g_requests.push_back(Request{ a_seq, std::string(a_name), std::move(a_payload), Clock::now() });
		}

		void Answered(std::uint32_t a_seq)
		{
			std::erase_if(g_requests, [&](const Request& r) { return r.seq == a_seq; });
		}

		// (mq-run round 149) the server's reference of a person the story made at run time -> this game's own copy (the actor its quest
		// alias holds here: each game's engine made its own under its own FF id). Under g_lock.
		std::map<std::uint32_t, RE::FormID> g_aliasLocal;

		RE::FormID Local(std::uint32_t a_server)
		{
			if (const auto it = g_aliasLocal.find(a_server); a_server && it != g_aliasLocal.end()) {
				return it->second;
			}
			if (servermade::Made(a_server)) {  // (r1015) a person the server made, a quest's created one (FD) too: this game's copy of it (0: none here)
				auto* copy = spawns::ActorOf(a_server);
				return copy ? copy->GetFormID() : 0;
			}
			return a_server ? spawns::ShownForm(quests::ToLocal(a_server)) : 0;  // (r1100: a placed one this game shows by a body made for it)
		}

		// (round 149) The running quests' aliases that hold this runtime-made person here, "QQQQQQQQ.N[,...]" (server quest ids); "" none.
		std::string AliasesOf(RE::TESObjectREFR* a_ref)
		{
			std::string out;
			auto*       arr = a_ref ? a_ref->extraList.GetByType<RE::ExtraAliasInstanceArray>() : nullptr;
			if (!arr) {
				return out;
			}
			for (auto* info : arr->aliases) {
				if (info && info->quest && info->alias && info->quest->IsRunning()) {
					if (const auto q = quests::ToServer(info->quest->GetFormID())) {
						out += std::format("{}{:08X}.{}", out.empty() ? "" : ",", q, info->alias->aliasID);
					}
				}
			}
			return out;
		}

		// ... and back: this game's actor in that quest alias (0: none here).
		RE::FormID AliasActor(std::uint32_t a_serverQuest, std::int32_t a_alias)
		{
			auto* quest = a_alias >= 0 ? RE::TESForm::LookupByID<RE::TESQuest>(quests::ToLocal(a_serverQuest)) : nullptr;
			const auto ref = quest ? quest->GetAliasedRef(static_cast<std::uint32_t>(a_alias)).get() : RE::NiPointer<RE::TESObjectREFR>{};
			return ref && ref->As<RE::Actor>() ? ref->GetFormID() : 0u;
		}

		// The live conversation the server told us about for this speaker (ours or another player's).
		Conv* Of(RE::FormID a_npc)
		{
			for (auto& [id, c] : g_convs) {
				if (c.npc == a_npc && !c.ended) {
					return &c;
				}
			}
			return nullptr;
		}

		Conv* Mine(RE::FormID a_npc)
		{
			auto* c = Of(a_npc);
			return c && c->holder == net::MyId() ? c : nullptr;
		}

		bool Armed() { return g_installed && g_ready && net::Enabled() && net::MyId() != 0; }

		// A person whose dialogue the server runs: a reference of the game's own (not a spawn of ours, not a player's body) the server knows.
		bool ServerPerson(RE::TESObjectREFR* a_ref)
		{
			auto* actor = a_ref ? a_ref->As<RE::Actor>() : nullptr;
			return actor && !avatars::IsBody(actor) && npcs::ActId(a_ref, gates::Get().talkServerMade) != 0;  // (r1015: one the server made too)
		}

		// ---- the engine's calls, taken over ---------------------------------------------------------------------------------------------
		RE::TESTopicInfo* PickThunk(RE::TESTopic* a_topic, std::uint8_t* a_flag, RE::TESObjectREFR* a_speaker, RE::TESObjectREFR* a_target, bool a5, void* a6, void* a7)
		{
			if (a_topic && a_speaker && g_ready) {
				std::scoped_lock l(g_lock);
				const auto npc = a_speaker->GetFormID(), topic = a_topic->GetFormID();
				const auto s = g_said.find({ npc, topic });
				const RE::FormID said = s != g_said.end() && Clock::now() < s->second.until ? s->second.info : 0;
				static const std::map<RE::FormID, RE::FormID> kNone;
				auto* c = Of(npc);
				// the server's conversation: its menu's entry for the topic, or the line it sent, or none; our own conversation never takes
				// the read-along memory (a line the party just said, used up, came back onto the next talker's menu: wire::PickInfo)
				if (const auto info = wire::PickInfo(c != nullptr, c && c->holder == net::MyId(), c ? c->menu : kNone, c ? c->lines : kNone, topic, said)) {
					if (c && c->holder == net::MyId() && c->opened && !c->seen && c->asked.size() < 24) {
						c->asked.emplace_back(topic, *info);
					}
					if (a_flag) {
						*a_flag = 0;
					}
					return *info ? RE::TESForm::LookupByID<RE::TESTopicInfo>(*info) : nullptr;
				}
			}
			return g_pick(a_topic, a_flag, a_speaker, a_target, a5, a6, a7);
		}

		// The topic of the menu's line `a_index` (the dialogue list's order, as the eyes and the gym count it).
		RE::TESTopic* TopicAt(RE::MenuTopicManager* a_topics, std::int32_t a_index)
		{
			if (!a_topics || !a_topics->dialogueList || a_index < 0) {
				return nullptr;
			}
			std::int32_t k = 0;
			for (auto* d : *a_topics->dialogueList) {
				if (d && k++ == a_index) {
					return d->parentTopic;
				}
			}
			return nullptr;
		}

		int IndexOf(RE::MenuTopicManager* a_topics, RE::FormID a_topic)
		{
			if (!a_topics || !a_topics->dialogueList) {
				return -1;
			}
			int k = 0;
			for (auto* d : *a_topics->dialogueList) {
				if (d) {
					if (d->parentTopic && d->parentTopic->GetFormID() == a_topic) {
						return k;
					}
					++k;
				}
			}
			return -1;
		}

		bool SelectThunk(RE::MenuTopicManager* a_topics, std::int32_t a_index)
		{
			{
				// a party conversation: the party's line (said here now, no `choose`), or a click held back for the vote
				const auto speaker = a_topics ? a_topics->speaker.get() : RE::NiPointer<RE::TESObjectREFR>{};
				auto*      at = TopicAt(a_topics, a_index);
				std::scoped_lock l(g_lock);
				auto*      c = speaker ? Mine(speaker->GetFormID()) : nullptr;
				const auto tf = at ? at->GetFormID() : 0u;
				const bool serverOwn = gates::Get().ownDialogueHold && Armed() && speaker && ServerPerson(speaker.get());
				const auto click = wire::OnClick(c && at, g_replay && tf == g_replay, c && c->voting, c && c->hasMenu, c && c->menu.contains(tf), c && c->votes.contains(tf), c && c->chose,
					serverOwn && !c);
				if (wire::ClearsSelection(click) && a_topics) {
					// held: the callback says the manager's selected line next whatever we return (TalkWire.h ClearsSelection); none, nothing said
					a_topics->selectedResponseNode = nullptr;
				}
				if (click == wire::Click::PartyLine) {
					g_replay = 0;
					// (the manager's wait to advance is its "script ran" callback's to end: EventQueuedThunk; it is not cleared here)
					const bool wait0 = a_topics->waitingToAdvance, greet0 = a_topics->isGreetingPlayer;
					const bool ok = g_selectAt(a_topics, a_index);
					logger::info("talk: the party's line {:08X} said in conversation {}: {} (before: waiting {}, greeting {}; after: waiting {}, greeting {})", tf,
						c ? std::format("{}", c->id) : std::string("(ended here already)"),
						ok ? "selected" : "NOT selected", wait0, greet0, a_topics->waitingToAdvance, a_topics->isGreetingPlayer);
					return ok;
				}
				if (click == wire::Click::HoldOwn) {
					// this game's own dialogue with a person the server runs (no conversation of ours there): never picked here; the engine's own
					// menu closed (OwnDialogueHold; mq-run round 74, leg 6: the host's own Iddra menu set MQ106 72 around the server's conversation)
					const auto* rd = Of(speaker->GetFormID());
					logger::info("talk: clicked line {} {:08X} with {:08X} in {}: not said here, the server's conversation decides (OwnDialogueHold)", a_index, tf,
						speaker->GetFormID(), rd ? std::format("conversation {} (read along: #{}'s)", rd->id, rd->holder) : std::string("this game's own dialogue (no conversation on the server)"));
					if (!rd) {
						if (auto* q = RE::UIMessageQueue::GetSingleton()) {
							q->AddMessage(RE::BSFixedString("Dialogue Menu"), RE::UI_MESSAGE_TYPE::kHide, nullptr);
						}
					}
					return false;
				}
				if (click == wire::Click::HoldVoting) {
					logger::info("talk: clicked line {} in conversation {}: the party is still voting", a_index, c->id);
					return false;
				}
				if (click == wire::Click::HoldStale) {
					// a line the server's menu does not hold (an older step's, still listed): the server never chose it, so it is not said here
					// either; said, it played on this one screen only (batch-1108-1403: the host's conversation 7, Freya's 3 and 6)
					logger::info("talk: clicked line {} {:08X} in conversation {}: not on the server's menu, not said", a_index, at->GetFormID(), c->id);
					return false;
				}
				if (click == wire::Click::HoldVote) {
					// the party says it together: to the vote; nothing is said here until the party's line comes back
					c->chose = true;
					c->picked = true;  // (the bye's why: the player's)
					c->voting = true;
					const auto seq = ++g_seq;
					Ask("choose", std::format("{} {} {} {:08X}", Pid(), seq, c->id, quests::ToServer(at->GetFormID())), seq);
					g_n.chosen++;
					logger::info("talk: chose {:08X} in conversation {} (seq {}): put to the party's vote (the manager: waiting {}, greeting {})", at->GetFormID(), c->id, seq,
						a_topics->waitingToAdvance, a_topics->isGreetingPlayer);
					RE::SendHUDMessage::ShowHUDMessage("Put to the party's vote");
					return false;
				}
			}
			const bool selected = g_selectAt(a_topics, a_index);
			auto*      node = selected && a_topics ? a_topics->selectedResponseNode : nullptr;
			auto*      line = node ? node->item : nullptr;
			auto*      topic = line ? (line->unk50 ? line->unk50 : line->parentTopic) : nullptr;   // (+0x50: the topic the engine itself says)
			const auto speaker = a_topics ? a_topics->speaker.get() : RE::NiPointer<RE::TESObjectREFR>{};
			if (topic && speaker) {
				std::scoped_lock l(g_lock);
				auto* c = Mine(speaker->GetFormID());
				if (c && c->menu.contains(topic->GetFormID()) && !c->chose) {
					// the player chose this topic: the server says its menu's line and runs the fragments; the engine says the same line here
					c->chose = true;
					c->picked = true;  // (the bye's why: the player's)
					const auto seq = ++g_seq;
					Ask("choose", std::format("{} {} {} {:08X}", Pid(), seq, c->id, quests::ToServer(topic->GetFormID())), seq);
					g_n.chosen++;
					logger::info("talk: chose {:08X} in conversation {} (seq {})", topic->GetFormID(), c->id, seq);
				} else if (c) {
					logger::info("talk: clicked line {} {:08X} in conversation {}: {}", a_index, topic->GetFormID(), c->id, c->chose ? "the last choice is not answered yet" : "not on the server's menu");
				}
			}
			return selected;
		}

		bool ServerLine(std::uint32_t a_info)
		{
			std::scoped_lock l(g_lock);
			if (g_serverInfos.contains(a_info)) {
				g_n.dropped++;
				return true;
			}
			return false;
		}

		void EventDirectThunk(void* a_holder, std::uint32_t a_info, void* a_speaker, std::uint32_t a_type, void* a_cb)
		{
			if (!ServerLine(a_info)) {
				g_eventDirect(a_holder, a_info, a_speaker, a_type, a_cb);
			}
		}

		// The menu's "script ran" callback (SkyrimVR 1.4.15 +0x298150, the queued event's callback object's slot 1, vtable 0x161C0A8):
		// with the manager waiting to advance it sets canSkip (+0xBA) and advanceRequested (+0xB6), then advances (0x576BC0). The End of
		// a line that has an info runs its TopicInfo event queued with that callback (0x5760C0 / 0x576C80 -> 0x3A26C0, param 4 = 1) and
		// clears canSkip first; the menu then waits ("is not being allowed to advance the menu waiting for the script run results",
		// 0x576900) until the VM calls it back. Dropping a server line's event dropped the callback too: the menu waited for good,
		// still greeting, and never built the next list (batch-1109-2235 probe-mq202-door: Esbern's greeting, then "the engine lists
		// [0003BD95], the server's menu [0003BD92 0003BD93] - STALE (greeting true)"). The server ran the fragment; this game calls the
		// callback itself, on the next frame (as the VM would, a frame or more later).
		constexpr std::uintptr_t kScriptRan = 0x298150;
		unsigned                 g_scriptRanDue{};

		std::uint64_t EventQueuedThunk(void* a_source, void* a_event)
		{
			const auto info = a_event ? *reinterpret_cast<std::uint32_t*>(static_cast<std::uint8_t*>(a_event) + 0x10) : 0u;
			if (info && ServerLine(info)) {
				if (*reinterpret_cast<void**>(a_event)) {  // (the event's callback object: the menu waits for it)
					std::scoped_lock l(g_lock);
					g_scriptRanDue++;
				}
				return 0;
			}
			return g_eventQueued(a_source, a_event);
		}

		bool ActivateThunk(RE::TESForm* a_self, RE::TESObjectREFR* a_target, RE::TESObjectREFR* a_activator, std::uint8_t a_arg3, RE::TESBoundObject* a_object, std::int32_t a_count)
		{
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* actor = a_target ? a_target->As<RE::Actor>() : nullptr;
			if (!g_bypass && player && a_activator == player && vote::Holding()) {
				vote::NotOffered("talk");  // (the slow vote hold: no other conversation starts before the party decides; the server refuses it too)
				return true;
			}
			// (mq-run round 127, [Experimental] TalkPartyWord) hostile to our player by the party's word (statepipe::PartyFoe: the server's fight
			// first, then a cause every game shares), not this engine's own IsHostileToActor alone: one game's anger is not the party's. The
			// server refuses a talk with an NPC it fights us with (`refused hostile`). Off: the engine's own test, as before
			const auto hostile = [&]() { return actor && player && (gates::Get().talkPartyWord ? statepipe::PartyFoe(actor) : actor->IsHostileToActor(player)); };
			if (!g_bypass && Armed() && player && a_activator == player && actor && !actor->IsDead() && (actor->IsInCombat() || hostile())) {
				// (no conversation: the engine's own use, which talks to no one fighting. Said, so a gym race-talk that never asked names why:
				// batch-1117-0309, Delphine kept fighting a stand-in after the server's restart)
				static std::map<RE::FormID, Clock::time_point> s_said;
				if (auto& t = s_said[a_target->GetFormID()]; Clock::now() - t > std::chrono::seconds(5)) {
					t = Clock::now();
					logger::info("talk: not asked: {:08X} is {} here", a_target->GetFormID(), actor->IsInCombat() ? "in combat" : "hostile to our player");
				}
			}
			// (our player's use on a person that goes on to the engine's own Activate (its dialogue, unless a script takes it): which
			// pass-through test let it, named once per person per 5 s. mq-run round 74: a Dialogue Menu with Iddra opened 0.7 s after a
			// refused claim with no `talk: asked` line, and which test passed it was not logged)
			const auto passed = [&](const char* a_why) {
				if (!player || a_activator != player || !actor) {
					return;
				}
				static std::map<RE::FormID, Clock::time_point> s_passed;
				if (auto& t = s_passed[a_target->GetFormID()]; Clock::now() - t > std::chrono::seconds(5)) {
					t = Clock::now();
					logger::info("talk: our use on {} ({:08X}) goes to the engine's own activation, not asked of the server: {}", actor->GetName(),
						a_target->GetFormID(), a_why);
				}
			};
			// (mq-run round 149) a person the story made at run time (MQ303's gatekeeper, alias 2: this game's own copy, under its own FF id)
			// is asked of the server by the quest aliases that hold it here (`alias=`); the server's own copy is the person talked to.
			// Before, every runtime form went to this game's own engine: its line's fragment ran here alone and the server refused the stage.
			const bool        runtime = a_target->GetFormID() >= 0xFF000000u;
			// (r1015, TalkServerMade) one the server made is named by its NetId, alias or no alias
			const auto        made = runtime && actor && !avatars::IsBody(actor) ? npcs::ActId(a_target, gates::Get().talkServerMade) : 0u;
			const std::string named = runtime && !made && gates::Get().talkRuntimeAlias && actor && !avatars::IsBody(actor) ? AliasesOf(a_target) : std::string();
			if (g_bypass || !Armed() || !player || a_activator != player || !actor || (runtime && !made && named.empty()) || actor->IsDead() ||
				avatars::IsBody(actor) || actor->IsInCombat() || hostile() || player->IsSneaking()) {
				passed(g_bypass                             ? "the bypass (the server's own conversation, opened here)" :
					   !Armed()                             ? "not armed (no server, or the talk gate off)" :
					   runtime && !made && named.empty()    ? "a runtime form (no running quest's alias holds it, or TalkRuntimeAlias=0)" :
					   actor->IsDead()                      ? "dead here" :
					   avatars::IsBody(actor)               ? "a player's body" :
					   actor->IsInCombat()                  ? "in combat here" :
					   hostile()                            ? "hostile to our player (the party's word)" :
					                                          "our player sneaking (a pickpocket)");
				return g_activate(a_self, a_target, a_activator, a_arg3, a_object, a_count);  // (a corpse, a player's body, a fight, a pickpocket)
			}
			const auto server = runtime ? made : quests::ToServer(a_target->GetFormID());
			if (!runtime && !server) {
				passed("no server form id for it (not in the server's data)");
				return g_activate(a_self, a_target, a_activator, a_arg3, a_object, a_count);
			}
			std::scoped_lock l(g_lock);
			if (g_held || Mine(a_target->GetFormID())) {
				return true;  // (asked already, the button held down; or ours and open)
			}
			const auto seq = ++g_seq;
			g_held = Held{ seq, a_self->GetFormID(), a_target->GetFormID(), a_object ? a_object->GetFormID() : 0, a_arg3, a_count };
			// the package the NPC runs here (an NPC the server doesn't drive runs in the games: GetAllowWorldInteractions reads it)
			auto*      pkg = actor->GetCurrentPackage();
			const auto pkgForm = pkg ? quests::ToServer(pkg->GetFormID()) : 0u;
			Ask("talk", std::format("{} {} {:08X} pkg={:08X}{}", Pid(), seq, server, pkgForm, named.empty() ? std::string() : " alias=" + named), seq);
			g_n.asked++;
			logger::info("talk: asked {:08X} (seq {}){}", server, seq,
				named.empty() ? std::string() : std::format(" for {:08X} '{}', a runtime person, by its aliases {}", a_target->GetFormID(), actor->GetName(), named));
			return true;  // held: the conversation opens when the server answers
		}

		// (mq-run round 225) the speaker's own branch (Actor vfunc 0x4D/0x4E) set to the server's conversation before the engine's Activate
		// (TalkWire.h OwnBranchStart): with a stale one the greeting asks only that branch's topic and opens no menu.
		void OwnBranch(const Conv& a_c, RE::Actor* a_actor)
		{
			if (!a_actor) {
				return;
			}
			auto*                   cur = a_actor->GetExclusiveBranch();
			const auto*             curStart = cur ? cur->startingTopic : nullptr;
			std::set<std::uint32_t> topics;
			RE::BGSDialogueBranch*  serverExcl{};
			for (const auto& [t, i] : a_c.lines) {
				topics.insert(t);
				auto* topic = RE::TESForm::LookupByID<RE::TESTopic>(t);
				auto* br = topic ? topic->ownerBranch : nullptr;
				if (br && br->startingTopic == topic && br->flags.any(RE::BGSDialogueBranch::Flag::kExclusive) && !serverExcl) {
					serverExcl = br;
				}
			}
			for (const auto& [t, i] : a_c.menu) {
				topics.insert(t);
			}
			const auto want = wire::OwnBranchStart(curStart ? curStart->GetFormID() : 0u, topics,
				serverExcl && serverExcl->startingTopic ? serverExcl->startingTopic->GetFormID() : 0u);
			if (want == (curStart ? curStart->GetFormID() : 0u)) {
				return;
			}
			RE::BGSDialogueBranch* next = want != 0 ? serverExcl : nullptr;
			logger::info("talk: conversation {}: {:08X}'s own branch {:08X} (start {:08X}) -> {:08X}: the server's conversation, not the engine's",
				a_c.id, a_c.npc, cur ? quests::ToServer(cur->GetFormID()) : 0u, curStart ? quests::ToServer(curStart->GetFormID()) : 0u,
				next ? quests::ToServer(next->GetFormID()) : 0u);
			a_actor->SetExclusiveBranch(next);
		}

		// (r740, TalkSeatedPuppet) the actor whose SetDialogueWithPlayer runs now on this thread (Character vfunc 0x41, wrapped), and its
		// flag (true: a conversation opens, false: it ends): the must-exit question asked inside it is about this actor's seat
		thread_local RE::Actor* t_dlgActor = nullptr;
		thread_local bool       t_dlgFlag = false;

		bool SetDlgThunk(RE::Actor* a_this, bool a_flag, bool a_forceGreet, RE::TESTopicInfo* a_topic)
		{
			auto* const prev = t_dlgActor;
			const bool  prevFlag = t_dlgFlag;
			t_dlgActor = a_this;
			t_dlgFlag = a_flag;
			const bool r = g_setDlg(a_this, a_flag, a_forceGreet, a_topic);
			t_dlgActor = prev;
			t_dlgFlag = prevFlag;
			return r;
		}

		bool MustExitThunk(RE::TESBoundObject* a_base)
		{
			const bool  engine = g_mustExit(a_base);
			auto* const actor = t_dlgActor;
			if (!engine || !actor) {
				return engine;
			}
			const auto id = actor->GetFormID();
			const bool answer = puppet::MustExitAnswer(engine, npcs::IsServerDriven(actor) || npcs::IsReplica(actor));
			if (answer != engine) {
				thread_local RE::FormID        s_npc = 0;
				thread_local bool              s_flag = false;
				thread_local Clock::time_point s_at{};
				const auto                     now = Clock::now();
				if (s_npc != id || s_flag != t_dlgFlag || now - s_at > std::chrono::seconds(30)) {
					s_npc = id, s_flag = t_dlgFlag, s_at = now;
					const auto seat = actor->GetOccupiedFurniture().get();
					logger::info("talk: {:08X} sits in {:08X}, a seat left to talk (\"Must Exit to Talk\"): a puppet's seat is the authority's and it never gets up "
					             "here, so the conversation's {} goes as for a chair, with it seated (TalkSeatedPuppet)",
						quests::ToServer(id), seat ? seat->GetFormID() : 0u, t_dlgFlag ? "open" : "end");
				}
			}
			return answer;
		}

		// ---- the server's answers -------------------------------------------------------------------------------------------------------
		// (mq-run round 301, [Experimental] TalkStageFirst; batch-1203-1207: the host's greet at MQ302 120 found no line on its 110) a
		// conversation the server started opens only once this game has the server's stage of its topics' quests (the greeting's
		// conditions read GetStage): quests::StageBehind names a stage not applied here and has the stage mirror set it at once. No wire
		// field: the ledger's stages come before the talk message on the same channel. Waits up to kFirstLine for the server's first line
		// or menu (it names the topic), then up to kStageCap for the stages, then opens anyway (logged). True: open now.
		constexpr auto kFirstLine = std::chrono::milliseconds(1000);
		constexpr auto kStageCap = std::chrono::seconds(5);
		bool StageFirst(Conv& a_c)
		{
			if (!a_c.serverStarted || a_c.stageChecked || !gates::Get().talkStageFirst) {
				return true;
			}
			const auto now = Clock::now();
			if (!a_c.stageWait) {
				a_c.stageWait = now;
			}
			const auto waited = now - *a_c.stageWait;
			if (a_c.lines.empty() && a_c.menu.empty() && waited < kFirstLine) {
				return false;  // (its greeting line is on its way: it names the quest)
			}
			std::set<RE::FormID> seenQuests;
			std::string          behind;
			auto                 check = [&](RE::FormID a_topic) {
				auto* topic = RE::TESForm::LookupByID<RE::TESTopic>(a_topic);
				auto* quest = topic ? topic->ownerQuest : nullptr;
				if (!quest || !seenQuests.insert(quest->GetFormID()).second) {
					return;
				}
				if (const auto st = quests::StageBehind(quest->GetFormID())) {
					behind += std::format(" {:08X} {} (here {})", quests::ToServer(quest->GetFormID()), *st, quest->GetCurrentStageID());
				}
			};
			for (const auto& [t, i] : a_c.lines) {
				check(t);
			}
			for (const auto& [t, i] : a_c.menu) {
				check(t);
			}
			const double s = std::chrono::duration<double>(waited).count();
			if (!behind.empty() && waited < kStageCap) {
				static std::uint32_t s_logged = 0;
				if (s_logged != a_c.id) {
					s_logged = a_c.id;
					logger::info("talk: conversation {} (started by the server): held: the server's stage{} not applied here yet (its lines' conditions read it); "
					             "the stage mirror sets it now (TalkStageFirst, cap {} s)",
						a_c.id, behind, kStageCap.count());
				}
				return false;
			}
			a_c.stageChecked = true;
			if (!behind.empty()) {
				logger::warn("talk: conversation {} (started by the server): the server's stage{} still not applied here after {:.1f} s: opened anyway (TalkStageFirst)", a_c.id,
					behind, s);
			} else if (s > 0.05) {
				logger::info("talk: conversation {} (started by the server): its quests' stages are the server's here after {:.2f} s: opened", a_c.id, s);
			}
			if (a_c.grantedAt) {
				a_c.grantedAt = now;  // (the granted bound counts from here: the pose wait keeps its time)
			}
			return true;
		}

		// (mq-run round 301) why our conversation ends here, sent as `byewhy <pid> <conv> <why>` before the bye (talk.rs SK_BYE_WHY; an
		// older server ignores the event): `lost` the person is gone here (no 3D, disabled, deleted), `goodbye` the player chose a line
		// or pressed a button within kInputWindow of the close, `engine` the menu closed (or never showed) with neither.
		std::atomic<std::int64_t> g_inputAt{ 0 };  // steady clock ms of the last button press
		constexpr std::int64_t    kInputWindow = 1500;
		std::string_view          ByeWhy(const Conv& a_c)
		{
			auto* who = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_c.npc);
			if (!who || !who->Is3DLoaded() || who->IsDisabled() || who->IsDeleted()) {
				return "lost";
			}
			const auto ms = std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now().time_since_epoch()).count();
			if (a_c.picked || (a_c.opened && ms - g_inputAt.load() < kInputWindow)) {
				return "goodbye";
			}
			return "engine";
		}
		void SendByeWhy(const Conv& a_c)
		{
			if (!gates::Get().talkStageFirst) {
				return;
			}
			const auto why = ByeWhy(a_c);
			Send("byewhy", std::format("{} {} {}", Pid(), a_c.id, why));
			logger::info("talk: conversation {} ends here: {}", a_c.id, why);
		}

		// (r598, GreetTakesPlayer) our player taken by a server-forced greet, as the engine's ForceGreet takes them: movement and jumping held
		// (only the bits that were on, given back as they were: Vote.cpp's HoldControls), the open retried. The player is not turned.
		// Leg 07 (batch-1211-0057, the embassy guard): one Activate fired while the bot ran on along the walkway, no menu in 6 s, `engine`.
		struct GreetHold
		{
			std::uint32_t     conv{};
			std::uint32_t     cleared{};  // the control bits we turned off (and turn back on)
			Clock::time_point since, lastTry;
			int               tries{ 1 };
		};
		std::optional<GreetHold> g_greetHold;

		void ReleasePlayer(std::string_view a_why)
		{
			if (!g_greetHold) {
				return;
			}
			std::uint32_t stored = controls::kNothingStored;
			if (auto* cm = RE::ControlMap::GetSingleton(); cm && g_greetHold->cleared) {
				if (gates::Get().holdsKeepStore) {
					// (r750) as the natives give controls back: a Dialogue Menu's stored copy too, or its close puts the hold back for good (leg 06,
					// batch-1214-0627: Freya given back with the menu up 0.1 s after the take, her movement and jumping off from the close on)
					controls::HoldOn(cm->GetRuntimeData(), g_greetHold->cleared, true, true);
					stored = cm->GetRuntimeData().storedControls.underlying();
				} else {
					cm->GetRuntimeData().enabledControls.set(static_cast<RE::UserEvents::USER_EVENT_FLAG>(g_greetHold->cleared));
				}
			}
			logger::info("talk: conversation {}: our player given back ({}; {} open tries, held {:.1f} s){}", g_greetHold->conv, a_why, g_greetHold->tries,
				std::chrono::duration<double>(Clock::now() - g_greetHold->since).count(),
				stored != controls::kNothingStored ? std::format("; the menu's stored controls {:08X} given them too (HoldsKeepStore)", stored) : std::string{});
			g_greetHold.reset();
		}

		void TakePlayer(const Conv& a_c, Clock::time_point a_now)
		{
			if (g_greetHold) {
				return;
			}
			GreetHold h;
			h.conv = a_c.id;
			h.since = h.lastTry = a_now;
			if (auto* cm = RE::ControlMap::GetSingleton()) {
				auto& en = cm->GetRuntimeData().enabledControls;
				h.cleared = en.underlying() & kGreetHeld;
				if (gates::Get().holdsKeepStore) {
					controls::HoldOn(cm->GetRuntimeData(), h.cleared, false, true);  // (r750: a stored copy, if a menu holds one, takes it too)
				} else {
					en.reset(static_cast<RE::UserEvents::USER_EVENT_FLAG>(h.cleared));
				}
			}
			// (the coordinator's review: the player is NOT turned. A turn the player did not make is a comfort fault in a headset, and the
			// engine's dialogue open does not need the player to face the speaker; the distance is for the log only)
			auto* player = RE::PlayerCharacter::GetSingleton();
			auto* npc = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_c.npc);
			float d = -1.0f;
			if (player && npc && npc->Is3DLoaded()) {
				d = player->GetPosition().GetDistance(npc->GetPosition());
			}
			g_greetHold = h;
			logger::info("talk: conversation {} (a forced greet) with {:08X}: our player is taken (movement and jumping held, controls 0x{:X}; the speaker {:.0f} away): the open is tried again until the menu is up",
				a_c.id, a_c.npc, h.cleared, d);
		}

		// (r1092, TalkOverLastLine; TalkWire.h ForgetsLastSpeaker, docs/re/AI.md 42) The manager forgets its last speaker before our Activate of
		// them, so the engine opens the conversation now. That line's End event (lastTopicInfo) goes with it: a server person's lines run their
		// fragments on the server, never here (EventQueuedThunk drops the event too).
		void ForgetLastSpeaker(RE::TESObjectREFR* a_target)
		{
			auto* topics = RE::MenuTopicManager::GetSingleton();
			const auto last = topics ? topics->lastSpeaker.get() : RE::NiPointer<RE::TESObjectREFR>{};
			if (!last || !a_target || !wire::ForgetsLastSpeaker(gates::Get().talkOverLastLine, ServerPerson(a_target), last->GetFormID(), a_target->GetFormID())) {
				return;
			}
			const auto line = topics->lastTopicInfo ? topics->lastTopicInfo->GetFormID() : 0u;
			topics->lastSpeaker.reset();
			topics->lastTopicInfo = nullptr;
			logger::info("talk: {:08X} still said {:08X} of a menu closed before: the server's conversation opens over it, not queued behind it (TalkOverLastLine)",
				a_target->GetFormID(), line);
		}

		// the player's Activate of the speaker again (TESNPC::Activate: the engine's dialogue open), past our talk hook
		void RetryOpen(const Conv& a_c)
		{
			auto* npc = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_c.npc);
			auto* base = npc ? npc->GetBaseObject() : nullptr;
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!g_activate || !npc || !base || !player || !npc->Is3DLoaded()) {
				return;
			}
			ForgetLastSpeaker(npc);
			g_bypass = true;
			g_activate(base, npc, player, 0, nullptr, 1);
			g_bypass = false;
		}

		// a_force: opened now whatever the pose (a greeting said without a menu: the conversation is over on the server already)
		void OpenHeld(Conv& a_c, bool a_force = false)
		{
			if (!g_held || g_held->target != a_c.npc) {
				return;
			}
			const auto h = *g_held;
			Answered(h.seq);
			auto* self = RE::TESForm::LookupByID(h.self);
			auto* target = RE::TESForm::LookupByID<RE::TESObjectREFR>(h.target);
			auto* player = RE::PlayerCharacter::GetSingleton();
			if (!self || !target || !player) {
				g_held.reset();
				return;
			}
			// TESNPC::Activate talks to no one getting into or out of a seat (sit state 1/2/4/5/6/8): no menu would show, and the 6 s menu
			// wait would say bye (batch-1117-0147/0309: a puppet Orgnar restrained in sit state 1, every granted conversation menu-less).
			// Its half-taken seat is let go and the open waits a moment for the pose; opened anyway at the cap (the engine decides then).
			if (!a_force && !StageFirst(a_c)) {
				return;  // (Update tries again; g_held kept)
			}
			const auto* ast = target->As<RE::Actor>() ? target->As<RE::Actor>()->AsActorState() : nullptr;
			const int   sit = ast ? static_cast<int>(ast->GetSitSleepState()) : 0;
			const auto  now = Clock::now();
			const double waited = a_c.poseWait ? std::chrono::duration<double>(now - *a_c.poseWait).count() : 0.0;
			const auto  rule = a_force ? puppet::Open::kAnyway : puppet::OpenRule(sit, waited, puppet::kPoseWait, a_c.poseWait.has_value());
			if (rule == puppet::Open::kWait) {
				if (!a_c.poseWait) {
					a_c.poseWait = now;
					const bool isPuppet = npcs::ForTalk(h.target, target->As<RE::Actor>());
					logger::info("talk: conversation {}: {:08X} is in sit state {} here (getting into or out of a seat: the engine would open no menu): {}; the menu waits up to {:.1f} s for its pose",
						a_c.id, h.target, sit, isPuppet ? "a puppet: stood up out of its half-taken seat" : "not a puppet here", puppet::kPoseWait);
				}
				return;  // (Update tries again; g_held kept: the button's repeats are swallowed meanwhile)
			}
			if (a_c.poseWait) {
				logger::info("talk: conversation {}: {:08X} in sit state {} after {:.1f} s: {}", a_c.id, h.target, sit, waited,
					rule == puppet::Open::kNow ? "opened" : "opened anyway (the engine decides)");
				a_c.poseWait.reset();
			}
			g_held.reset();
			a_c.opened = true;
			a_c.grantedAt.reset();
			a_c.openedAt = Clock::now();
			if (gates::Get().talkOwnBranch) {
				OwnBranch(a_c, target->As<RE::Actor>());
			}
			ForgetLastSpeaker(target);
			g_bypass = true;
			g_activate(self, target, player, h.arg3, h.object ? RE::TESForm::LookupByID<RE::TESBoundObject>(h.object) : nullptr, h.count);
			g_bypass = false;
			g_n.opened++;
		}

		bool SayAs(RE::FormID a_npc, RE::FormID a_topic, RE::FormID a_info)
		{
			auto* npc = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_npc);
			auto* topic = RE::TESForm::LookupByID<RE::TESTopic>(a_topic);
			if (!npc || !topic || !npc->Is3DLoaded()) {
				return false;  // (not near: nothing to hear)
			}
			if (!REL::Module::IsVR()) {
				return false;  // (kPapyrusSay is SkyrimVR 1.4.15's, SE 55689: docs/design/flat-players.md)
			}
			g_said[{ a_npc, a_topic }] = Said{ a_info, Clock::now() + kSayKeep };
			static const REL::Relocation<Say_t> say{ REL::Offset(kPapyrusSay) };
			say(nullptr, 0, npc, topic, nullptr, false);
			g_n.said++;
			return true;
		}

		void SayHere(const Conv& a_c, RE::FormID a_topic, RE::FormID a_info)
		{
			SayAs(a_c.npc, a_topic, a_info);
		}

		std::string Who(std::uint16_t a_id)
		{
			const auto n = net::NameOf(a_id);
			return n.empty() ? std::format("#{}", a_id) : n;
		}

		// Another player's conversation's menu, on this screen: who is talking to whom, and the lines (the party's marked).
		void ReadAlong(const Conv& a_c, const wire::Msg& a_m)
		{
			auto*       npc = RE::TESForm::LookupByID<RE::TESObjectREFR>(a_c.npc);
			std::string text = std::format("{} talks to {}:", Who(a_c.holder), npc && npc->GetName() && *npc->GetName() ? npc->GetName() : "them");
			int         k = 0;
			for (std::size_t i = 0; i < a_m.items.size(); ++i) {
				if (i < a_m.hidden.size() && a_m.hidden[i]) {
					continue;
				}
				auto*       t = RE::TESForm::LookupByID<RE::TESTopic>(Local(a_m.items[i].first));
				const char* words = t && t->GetFullName() && *t->GetFullName() ? t->GetFullName() : "...";
				text += std::format(" {}. {}{}", ++k, words, i < a_m.voted.size() && a_m.voted[i] ? " (party vote)" : "");
			}
			RE::SendHUDMessage::ShowHUDMessage(text.c_str());
		}

		void Apply(const sk::net::ModEvent& a_e)
		{
			const auto m = wire::Parse(a_e.name, a_e.payload);
			if (!m) {
				logger::warn("talk: unreadable {} '{}'", a_e.name, a_e.payload);
				return;
			}
			std::scoped_lock l(g_lock);
			if (m->kind == wire::Kind::Ready) {
				if (!g_ready) {
					logger::info("talk: on: the server decides conversations");
				}
				g_ready = true;
				// (a join: the server's snapshot that follows re-tells the conversations still open; another player's we read along, from a
				// server that has since restarted and numbers from 1 again, would swallow a new one's lines: wire::NewConversation)
				const auto before = g_convs.size();
				std::erase_if(g_convs, [](const auto& kv) { return !(kv.second.opened && kv.second.holder == net::MyId()); });
				if (before != g_convs.size()) {
					logger::info("talk: joined: {} conversation(s) read along before forgotten", before - g_convs.size());
				}
				for (const auto& [id, c] : g_convs) {
					if (c.seen) {
						Send("open", std::format("{} {}", Pid(), id));  // (ours, shown: said again, an `open` lost with the connection)
					}
				}
				return;
			}
			if (m->kind == wire::Kind::Talking && m->alias >= 0 && gates::Get().talkRuntimeAlias) {
				// (round 149) the server's runtime person, named by its quest alias: this game's own copy speaks its lines
				const auto mine = AliasActor(m->aliasQuest, m->alias);
				if (mine && g_aliasLocal[m->npc] != mine) {
					logger::info("talk: the server's {:08X} is {:08X} here (quest {:08X} alias {}, a person the story made at run time)", m->npc, mine, m->aliasQuest, m->alias);
				} else if (!mine) {
					logger::info("talk: the server's {:08X} (quest {:08X} alias {}) has no actor in that alias here: its conversation is not shown", m->npc, m->aliasQuest, m->alias);
				}
				if (mine) {
					g_aliasLocal[m->npc] = mine;
				}
			}
			if (m->kind == wire::Kind::Talking) {
				if (const auto it = g_convs.find(m->conv); it != g_convs.end() && wire::NewConversation(true, it->second.npc, Local(m->npc))) {
					logger::info("talk: conversation {} is with {:08X} now, not {:08X}: a new conversation (the server numbers from 1 again)", m->conv, m->npc, it->second.npc);
					g_convs.erase(it);
				}
			}
			if (m->kind == wire::Kind::Voting && !g_convs.contains(m->conv)) {
				Answered(m->seq);
				return;  // (a conversation over already)
			}
			auto& c = g_convs[m->conv];
			if (m->kind != wire::Kind::Busy && m->kind != wire::Kind::Refused) {
				c.id = m->conv;
				if (!c.npc && m->npc) {
					c.npc = Local(m->npc);
				}
			}
			switch (m->kind) {
			case wire::Kind::Talking:
				c.holder = m->holder;
				c.npc = Local(m->npc);
				if (m->holder == net::MyId() && !c.opened && !c.ended) {
					if (!c.grantedAt) {
						c.grantedAt = Clock::now();
					}
					if (g_held && g_held->target == c.npc) {
						c.heldSeq = g_held->seq;
					} else if (!g_held) {
						// the server started it (a forced greet: server-rs/src/forcegreet.rs): no Activate of ours is held, so this game holds one
						// for the NPC now (the player activating the person, as TESNPC::Activate opens a conversation) and the menu, or a lone
						// greeting's end, opens it as any granted conversation. Its seq is a fresh one never sent (nothing to answer or resend); the
						// conversation keeps it, so its `end` clears this hold (puppet::EndClearsHeld) and a later Activate is never swallowed.
						auto* npcRef = RE::TESForm::LookupByID<RE::TESObjectREFR>(c.npc);
						auto* base = npcRef ? npcRef->GetBaseObject() : nullptr;
						if (npcRef && base) {
							g_held = Held{ ++g_seq, base->GetFormID(), c.npc, 0, 0, 1 };
							c.heldSeq = g_held->seq;
							c.serverStarted = true;
							logger::info("talk: conversation {} with {:08X} was started by the server (a forced greet): opened here as ours", m->conv, m->npc);
						}
					}
				}
				logger::info("talk: talking {:08X} conversation {} holder {}{}", m->npc, m->conv, Who(m->holder), m->holder == net::MyId() ? " (ours)" : "");
				break;
			case wire::Kind::Line:
				{
					if (!c.steps.insert(m->step).second) {
						break;  // (a repeat: applied once)
					}
					const auto topic = Local(m->topic), info = Local(m->info);
					c.lines[topic] = info;
					c.chose = false;
					g_serverInfos.insert(info);
					g_n.lines++;
					std::erase_if(g_requests, [](const Request& r) { return r.name == "choose"; });
					logger::info("talk: line {:08X} {:08X} conversation {} step {}{}", m->topic, m->info, m->conv, m->step, m->vote ? std::format(" (the party's vote {})", m->vote) : std::string());
					if (c.holder != net::MyId()) {
						SayHere(c, topic, info);  // (ours: the engine says it in our conversation)
					} else if (c.voting) {
						// the party's line: selected in our open menu as a click would (the engine says it here, the picker giving it), once the
						// vote's box has gone (Update)
						c.voting = false;
						g_pending = Replay{ c.id, topic, info, Clock::now() };
						logger::info("talk: the party chose {:08X} in conversation {}: said in our menu once the vote's box is gone", m->topic, m->conv);
					}
				}
				break;
			case wire::Kind::Menu:
				if (c.hasMenu && m->step < c.menuStep) {
					break;  // (an older menu, late)
				}
				c.hasMenu = true;
				c.menuStep = m->step;
				c.menu.clear();
				c.votes.clear();
				for (std::size_t k = 0; k < m->items.size(); ++k) {
					const auto& [t, i] = m->items[k];
					c.menu[Local(t)] = Local(i);
					g_serverInfos.insert(Local(i));
					if (k < m->voted.size() && m->voted[k]) {
						c.votes.insert(Local(t));
					}
				}
				if (!c.opened) {
					OpenHeld(c);
				}
				if (c.shownStep != m->step) {
					c.shownStep = m->step;
					const bool ours = c.holder == net::MyId();
					logger::info("talk: menu conversation {} step {}: {} lines, {} the party votes on ({})", m->conv, m->step, m->items.size(), c.votes.size(),
						ours ? std::string("ours") : std::format("the read-along: {}'s conversation", Who(c.holder)));
					if (!ours) {
						ReadAlong(c, *m);
					}
				}
				break;
			case wire::Kind::End:
				if (!c.opened && !c.ended && !c.lines.empty()) {
					OpenHeld(c, true);  // a greeting said without a menu (TESNPC::Activate): the engine says it, the server's line
				}
				// (only this conversation's own held activation: a late or repeated `end` of an earlier conversation with the same person
				// cleared the next one's, which then never opened: batch-1117-0543, puppet::EndClearsHeld)
				if (g_held && g_held->target == c.npc && puppet::EndClearsHeld(g_held->seq, c.heldSeq)) {
					Answered(g_held->seq);
					g_held.reset();  // (nothing to say)
				}
				{
					const auto n0 = g_requests.size();  // (our bye for it is answered: the end has no seq, puppet::EndAnswersBye)
					std::erase_if(g_requests, [&](const Request& r) { return puppet::EndAnswersBye(r.name, r.payload, m->conv); });
					if (n0 != g_requests.size()) {
						logger::info("talk: bye conversation {} answered", m->conv);
					}
				}
				c.ended = true;
				logger::info("talk: end {:08X} conversation {}", m->npc, m->conv);
				break;
			case wire::Kind::Busy:
				g_convs.erase(m->conv);  // (conv is 0 here: not a conversation)
				Answered(m->seq);
				if (g_held && g_held->seq == m->seq) {
					g_held.reset();
					RE::SendHUDMessage::ShowHUDMessage(std::format("{} is talking to them", Who(m->holder)).c_str());
					g_n.busy++;
				}
				logger::info("talk: busy {:08X} held by {} (seq {})", m->npc, Who(m->holder), m->seq);
				break;
			case wire::Kind::Refused:
				g_convs.erase(m->conv);
				Answered(m->seq);
				if (g_held && g_held->seq == m->seq) {
					g_held.reset();
				}
				g_n.refused++;
				logger::info("talk: refused (seq {}): {}", m->seq, m->why);
				break;
			case wire::Kind::Voting:
				Answered(m->seq);
				vote::Proposed(m->vote);
				logger::info("talk: conversation {}: our choice (seq {}) is the party's vote {}", m->conv, m->seq, m->vote);
				break;
			case wire::Kind::Ready:
				break;
			}
		}
	}

	void Install()
	{
		if (!REL::Module::IsVR()) {
			logger::info("talk: not VR: the vanilla dialogue (the hooked calls are SkyrimVR.exe 1.4.15's)");
			return;
		}
		const auto at = [](std::uintptr_t a_off) { return REL::Relocation<std::uintptr_t>{ REL::Offset(a_off) }.address(); };
		std::vector<std::uintptr_t> calls(kPickCalls.begin(), kPickCalls.end());
		calls.insert(calls.end(), { kSelectCall, kEventDirectCall, kEventQueuedCall });
		for (auto off : calls) {
			if (*reinterpret_cast<std::uint8_t*>(at(off)) != 0xE8) {
				logger::error("talk: +0x{:X} is not the call it should be: not hooked (this game keeps the vanilla dialogue)", off);
				return;
			}
		}
		g_tramp.create(16 * (calls.size() + 1));
		for (auto off : kPickCalls) {
			g_pick = reinterpret_cast<Pick_t>(g_tramp.write_call<5>(at(off), &PickThunk));  // (all eight call SE 25017)
		}
		g_selectAt = reinterpret_cast<SelectAt_t>(g_tramp.write_call<5>(at(kSelectCall), &SelectThunk));
		g_eventDirect = reinterpret_cast<EventDirect_t>(g_tramp.write_call<5>(at(kEventDirectCall), &EventDirectThunk));
		g_eventQueued = reinterpret_cast<EventQueued_t>(g_tramp.write_call<5>(at(kEventQueuedCall), &EventQueuedThunk));
		g_activate = reinterpret_cast<ActivateFn>(REL::Relocation<std::uintptr_t>{ RE::TESNPC::VTABLE[0] }.write_vfunc(kActivateSlot, reinterpret_cast<std::uintptr_t>(&ActivateThunk)));
		{
			const auto* head = reinterpret_cast<const std::uint8_t*>(at(kAddTopic));
			if (std::equal(kAddTopicHead.begin(), kAddTopicHead.end(), head)) {
				g_addTopic = reinterpret_cast<AddTopic_t>(at(kAddTopic));
			} else {
				logger::warn("talk: +0x{:X} is not the menu's add: a party line missing from our menu is said by the NPC alone", kAddTopic);
			}
		}
		{
			// (r740; [Experimental] TalkSeatedPuppet productionized by r760: always hooked) SetDialogueWithPlayer's must-exit call and Character's
			// SetDialogueWithPlayer, only when both are what this build has (the CALL to +0x22B1A0, the slot holding +0x5D8340; another plugin's
			// hook or another build: left alone, the engine's answer stands)
			const auto                      site = at(kMustExitCall);
			const auto*                     code = reinterpret_cast<const std::uint8_t*>(site);
			std::int32_t                    rel = 0;
			REL::Relocation<std::uintptr_t> vtbl{ RE::Character::VTABLE[0] };
			std::memcpy(&rel, code + 1, sizeof(rel));
			const auto slot = *reinterpret_cast<const std::uintptr_t*>(vtbl.address() + kSetDlgSlot * sizeof(std::uintptr_t));
			if (code[0] == 0xE8 && site + 5 + static_cast<std::intptr_t>(rel) == at(kMustExit) && slot == at(kSetDlg)) {
				static SKSE::Trampoline tramp{ "shieldkin-talk-seated" };
				tramp.create(32);
				g_mustExit = reinterpret_cast<MustExit_t>(tramp.write_call<5>(site, &MustExitThunk));
				g_setDlg = reinterpret_cast<SetDlg_t>(vtbl.write_vfunc(kSetDlgSlot, reinterpret_cast<std::uintptr_t>(&SetDlgThunk)));
				logger::info("talk: SetDialogueWithPlayer's must-exit test hooked: a puppet seated where it must get up to talk opens and ends a conversation seated (TalkSeatedPuppet)");
			} else {
				logger::warn("talk: +0x{:X} is not SetDialogueWithPlayer's call of the furniture's must-exit test here, or Character's slot 0x{:X} is not it: "
				             "TalkSeatedPuppet not hooked",
					kMustExitCall, kSetDlgSlot);
			}
		}
		g_seq = static_cast<std::uint32_t>(std::time(nullptr) & 0xFFFFF) * 1000;  // (a relaunch starts above its last game's numbers)
		g_installed = true;
		logger::info("talk: hooked; conversations wait for the server once it says ready");
	}

	std::size_t ForgetRun()  // (r1097, NewRun.h)
	{
		std::scoped_lock l(g_lock);
		const auto n = g_inbox.size() + g_said.size();
		g_newRun.Set();
		g_inbox.clear(), g_said.clear();  // (its conversations: at its `ready`, below; g_serverInfos stands: a line's fragments are never this game's)
		return n;
	}

	void OnModEvent(const sk::net::ModEvent& a_event)
	{
		if (a_event.ns != kNs || !g_installed) {
			return;
		}
		std::scoped_lock l(g_lock);
		g_inbox.push_back(a_event);
	}

	void Update()
	{
		if (!g_installed) {
			return;
		}
		std::deque<sk::net::ModEvent> in;
		{
			std::scoped_lock l(g_lock);
			in.swap(g_inbox);
			if (g_newRun.Take()) {
				g_aliasLocal.clear();  // (r1097: a character the last server made has a number that is another's in this run)
			}
		}
		for (auto& e : in) {
			Apply(e);
		}
		// the server's lines' "script ran" callbacks (EventQueuedThunk), now, on the main thread, outside our lock
		unsigned due = 0;
		{
			std::scoped_lock l(g_lock);
			std::swap(due, g_scriptRanDue);
		}
		if (due && REL::Module::IsVR()) {  // (only the VR hooks set it; kScriptRan is SkyrimVR 1.4.15's)
			static const REL::Relocation<void (*)()> scriptRan{ REL::Offset(kScriptRan) };
			auto* topics = RE::MenuTopicManager::GetSingleton();
			const bool wait0 = topics && topics->waitingToAdvance, greet0 = topics && topics->isGreetingPlayer;
			for (unsigned k = 0; k < due; ++k) {
				scriptRan();
			}
			g_n.scriptRan += due;
			logger::info("talk: the server ran the line's script: the menu's callback called {} time(s) (before: waiting {}, greeting {}; after: waiting {}, greeting {})", due,
				wait0, greet0, topics && topics->waitingToAdvance, topics && topics->isGreetingPlayer);
		}
		std::scoped_lock l(g_lock);
		const auto now = Clock::now();
		for (auto it = g_requests.begin(); it != g_requests.end();) {
			const auto age = now - it->since;
			if (age > kGiveUp) {
				g_n.gaveUp++;
				logger::info("talk: no answer to {} (seq {})", it->name, it->seq);
				if (g_held && g_held->seq == it->seq) {
					g_held.reset();
					RE::SendHUDMessage::ShowHUDMessage("No answer from the server: try again");
				}
				it = g_requests.erase(it);
				continue;
			}
			if (it->sends <= kResend.size() && age > kResend[it->sends - 1]) {
				Send(it->name, it->payload);  // (the same sequence number: a repeat is the same request)
				it->sends++;
				g_n.resent++;
			}
			++it;
		}
		// our conversation's menu closed (Goodbye, walked away) while the server still holds it: bye
		auto*      ui = RE::UI::GetSingleton();
		const bool open = ui && ui->IsMenuOpen("Dialogue Menu");
		{
			// (OwnDialogueHold, TalkWire.h EngineOwnMenu) a Dialogue Menu that opens with a person the server runs while the server holds no
			// conversation with them that this game knows of, and no Activate of ours waits on it: the engine's own (a use that went past
			// the talk hook). Closed at once, before a pick (mq-run round 74, leg 6).
			static bool s_wasOpen = false;
			if (open && !s_wasOpen && gates::Get().ownDialogueHold) {
				auto*      topics = RE::MenuTopicManager::GetSingleton();
				const auto speaker = topics ? topics->speaker.get() : RE::NiPointer<RE::TESObjectREFR>{};
				const auto id = speaker ? speaker->GetFormID() : 0u;
				if (speaker && wire::EngineOwnMenu(Armed(), ServerPerson(speaker.get()), Of(id) != nullptr, g_held && g_held->target == id)) {
					logger::info("talk: a Dialogue Menu with {:08X} opened by this game's engine alone (no conversation on the server): closed, the server's conversation decides (OwnDialogueHold)", id);
					if (auto* q = RE::UIMessageQueue::GetSingleton()) {
						q->AddMessage(RE::BSFixedString("Dialogue Menu"), RE::UI_MESSAGE_TYPE::kHide, nullptr);
					}
				}
			}
			s_wasOpen = open;
		}
		if (g_pending && !g_pending->sent) {
			auto&      r = *g_pending;
			const bool box = ui && ui->IsMenuOpen(RE::MessageBoxMenu::MENU_NAME);
			if (!box || now - r.since > kReplayWait) {
				const auto it = g_convs.find(r.conv);
				auto*      topics = RE::MenuTopicManager::GetSingleton();
				int        at = open && it != g_convs.end() ? IndexOf(topics, r.topic) : -1;
				logger::info("talk: the party's line {:08X} in conversation {}: menu line {}{}", r.topic, r.conv, at, box ? " (the vote's box still up)" : "");
				const bool ours = it != g_convs.end() && it->second.holder == net::MyId() && !it->second.ended;
				if (wire::ReplayRule(open, ours, at, g_addTopic != nullptr && topics && topics->dialogueList) == wire::Replay::AddThenSelect) {
					// not on our menu (built from the last line's choices before the server's next menu had it): the engine's own add puts the
					// topic there, the picker giving the server's line, and it is selected as a click; the engine then says it in the conversation
					// and builds the next list from its choices (said by the NPC alone, the menu stayed a step behind: wire::ReplayRule)
					auto* topic = RE::TESForm::LookupByID<RE::TESTopic>(r.topic);
					auto* entry = topic ? g_addTopic(topics, topic, nullptr, false) : nullptr;
					at = IndexOf(topics, r.topic);
					logger::info("talk: the party's line {:08X} in conversation {}: not on our menu; added by the engine's add ({}): menu line {}", r.topic, r.conv,
						entry ? "an entry" : "no entry", at);
				}
				if (at >= 0) {
					g_replay = r.topic;
					eyes::ActivateLine("Dialogue Menu", at, 1);
					r.sent = true;
					r.sentAt = now;
				} else {
					if (it != g_convs.end()) {
						SayHere(it->second, r.topic, r.info);  // (our menu closed or the line not on it: the NPC says it as to anyone)
					}
					g_pending.reset();
				}
			}
		} else if (g_pending && now - g_pending->sentAt > kReplayLook) {
			// what the engine lists now against the server's menu: the next pick needs the server's lines on the engine's list
			const auto  r = *g_pending;
			g_pending.reset();
			auto*       topics = RE::MenuTopicManager::GetSingleton();
			std::string engine, server;
			if (topics && topics->dialogueList) {
				for (auto* d : *topics->dialogueList) {
					if (d && d->parentTopic) {
						engine += std::format(" {:08X}", d->parentTopic->GetFormID());
					}
				}
			}
			bool stale = true;
			if (const auto it = g_convs.find(r.conv); it != g_convs.end()) {
				for (const auto& [t, i] : it->second.menu) {
					server += std::format(" {:08X}", t);
					stale = stale && engine.find(std::format("{:08X}", t)) == std::string::npos;
				}
			}
			logger::info("talk: after the party's line {:08X} in conversation {}: the engine lists [{} ], the server's menu [{} ]{}{}", r.topic, r.conv, engine, server,
				stale && !server.empty() ? " - STALE" : "",
				topics ? std::format(" (waiting to advance {}, advancing {}, greeting {})", topics->waitingToAdvance, topics->advanceInProgress, topics->isGreetingPlayer) : std::string());
		}
		for (auto& [id, c] : g_convs) {
			if (c.holder == net::MyId() && c.grantedAt && c.stageWait && !c.stageChecked && !c.opened && !c.ended) {
				OpenHeld(c);  // (TalkStageFirst: waiting on the server's stage here; its own cap, then the granted bound from there)
			} else if (c.holder == net::MyId() && c.grantedAt) {
				// our granted conversation, not opened: never waits without a bound (puppet::GrantedRule)
				const double since = std::chrono::duration<double>(now - *c.grantedAt).count();
				switch (puppet::GrantedRule(c.opened, c.ended, g_held && g_held->target == c.npc, since)) {
				case puppet::Granted::kTryOpen:
					OpenHeld(c);  // (waiting on the person's pose: opened once talkable, or anyway at the cap)
					break;
				case puppet::Granted::kBye:
					{
						c.ended = true;
						c.poseWait.reset();
						if (g_held && g_held->target == c.npc) {
							Answered(g_held->seq);
							g_held.reset();
						}
						SendByeWhy(c);
						const auto seq = ++g_seq;
						Ask("bye", std::format("{} {} {}", Pid(), seq, id), seq);
						logger::info("talk: bye conversation {} (seq {}): granted {:.1f} s ago and never opened here (the NPC released)", id, seq, since);
					}
					break;
				case puppet::Granted::kWait:
				case puppet::Granted::kNothing:
					break;
				}
			}
			if (c.holder == net::MyId() && !c.ended && (c.opened || c.poseWait)) {
				npcs::HoldForTalk(c.npc);  // (a puppet's seat is not taken again under our conversation)
			}
		}
		if (g_greetHold) {
			// (r598) the controls always come back: the menu up, the conversation over or gone, the connection gone, a load, the cap
			const auto it = g_convs.find(g_greetHold->conv);
			const bool loading = ui && ui->IsMenuOpen("Loading Menu");
			const char* why = !gates::Get().greetTakesPlayer ? "the setting is off"
			                  : !Armed()                      ? "the connection went"
			                  : loading                       ? "a load"
			                  : it == g_convs.end()           ? "the conversation is gone"
			                  : it->second.ended              ? "the conversation ended"
			                  : open || it->second.seen       ? "the menu is up"
			                  : now - g_greetHold->since > kGreetHoldMax ? "held the longest it may be"
			                                                             : nullptr;
			if (why) {
				ReleasePlayer(why);
			}
		}
		for (auto& [id, c] : g_convs) {
			if (c.holder != net::MyId() || !c.opened || c.ended) {
				continue;
			}
			if (!c.seen && open) {
				// shown: the server no longer counts it as granted and unopened (talk.rs tick_unopened ends one after 20 s)
				Send("open", std::format("{} {}", Pid(), id));
			}
			c.seen = c.seen || open;
			// (r598, GreetTakesPlayer) a forced greet the server started with us whose menu is not up: our player is taken and the open tried
			// again, up to kGreetWait; the 6 s bound for every other conversation
			const bool takes = gates::Get().greetTakesPlayer && c.serverStarted && !c.seen;
			if (takes && now - c.openedAt <= kGreetWait) {
				if (!g_greetHold) {
					TakePlayer(c, now);
				} else if (g_greetHold->conv == c.id && now - g_greetHold->lastTry >= kGreetRetry) {
					g_greetHold->lastTry = now;
					g_greetHold->tries++;
					RetryOpen(c);
				}
			}
			if ((c.seen && !open) || (!c.seen && now - c.openedAt > (takes ? kGreetWait : kMenuWait))) {
				c.ended = true;
				SendByeWhy(c);
				const auto seq = ++g_seq;
				Ask("bye", std::format("{} {} {}", Pid(), seq, id), seq);
				logger::info("talk: bye conversation {} (seq {})", id, seq);
				if (!c.seen) {
					// (mq-run round 200, diagnosis only) why no menu: what the engine asked the picker, and the person's state here
					std::string asked;
					for (const auto& [t, i] : c.asked) {
						asked += std::format(" {:08X}->{:08X}", quests::ToServer(t), i ? quests::ToServer(i) : 0u);
					}
					auto*      who = RE::TESForm::LookupByID<RE::Actor>(c.npc);
					auto*      pkg = who ? who->GetCurrentPackage() : nullptr;
					const auto* ast = who ? who->AsActorState() : nullptr;
					// (r740) the seat it holds, and whether that seat must be left to talk: the engine then waits for a get-up a puppet never makes
					const auto  seat = who ? who->GetOccupiedFurniture().get() : RE::NiPointer<RE::TESObjectREFR>{};
					const auto* seatBase = seat ? seat->GetBaseObject() : nullptr;
					const auto* seatFurn = seatBase ? seatBase->As<RE::TESFurniture>() : nullptr;
					const bool  mustExit = seatFurn && puppet::MustExitToTalk(seatFurn->furnFlags.underlying());
					logger::info("talk: conversation {}: no menu in {} s; the engine asked {} topic(s) for {:08X}:{}; its package here {:08X}, sit state {}, in combat {}, seat {:08X}{}",
						id, kMenuWait.count(), c.asked.size(), c.npc, asked.empty() ? " none" : asked, pkg ? quests::ToServer(pkg->GetFormID()) : 0u,
						ast ? static_cast<int>(ast->GetSitSleepState()) : -1, who && who->IsInCombat(), seat ? seat->GetFormID() : 0u,
						mustExit ? " (a seat left to talk: the engine waits for its get-up; TalkSeatedPuppet)" : "");
				}
			}
		}
		std::erase_if(g_convs, [](const auto& kv) {
			// (r1088) not one whose party line still waits for the vote's box: a goodbye's line and end come together
			return kv.second.ended && !wire::KeepsEnded(gates::Get().goodbyeSaid, g_pending && !g_pending->sent && g_pending->conv == kv.first);
		});
		if (g_greetHold && !g_convs.contains(g_greetHold->conv)) {
			ReleasePlayer("the conversation ended");
		}
		std::erase_if(g_said, [&](const auto& kv) { return now >= kv.second.until; });
	}

	void OnInput()
	{
		g_inputAt = std::chrono::duration_cast<std::chrono::milliseconds>(Clock::now().time_since_epoch()).count();
	}

	bool ServerRanLine(RE::FormID a_info)
	{
		std::scoped_lock l(g_lock);
		return g_installed && g_serverInfos.contains(a_info);
	}

	bool SayLine(RE::FormID a_npc, RE::FormID a_topic, RE::FormID a_info)
	{
		std::scoped_lock l(g_lock);    // (r899: g_said and the server's lines are the dialogue's state)
		g_serverInfos.insert(a_info);  // (its fragments ran on the server: not run here, ServerRanLine)
		return SayAs(a_npc, a_topic, a_info);
	}

	std::uint32_t GreetedBy()
	{
		std::scoped_lock l(g_lock);
		if (!g_installed || !gates::Get().greetTakesPlayer) {
			return 0;
		}
		for (const auto& [id, c] : g_convs) {
			if (c.serverStarted && c.holder == net::MyId() && !c.ended) {
				return quests::ToServer(c.npc);
			}
		}
		return 0;
	}

	bool VoteLine(RE::FormID a_speaker, RE::FormID a_topic)
	{
		std::scoped_lock l(g_lock);
		const auto* c = Of(a_speaker);
		return c && c->votes.contains(a_topic);
	}

	std::string Summary()
	{
		std::scoped_lock l(g_lock);
		return std::format("talk: {}; asked {}, opened {}, busy {}, refused {}, lines {} (said here {}), chosen {}, fragments left to the server {} (their menu callbacks called {}), resent {}, gave up {}; {} conversations",
			!g_installed ? "off" : g_ready ? "on" : "waiting for the server", g_n.asked, g_n.opened, g_n.busy, g_n.refused, g_n.lines, g_n.said, g_n.chosen, g_n.dropped, g_n.scriptRan,
			g_n.resent, g_n.gaveUp, g_convs.size());
	}
}
