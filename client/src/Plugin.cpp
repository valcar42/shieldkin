#include "PCH.h"

#include "Eyes.h"
#include "FormFactory.h"
#include "Fight.h"
#include "Senses.h"
#include "Net.h"
#include "Avatars.h"
#include "Attack.h"
#include "Drive.h"
#include "Battle.h"
#include "CombatFx.h"
#include "Frame.h"
#include "Gestures.h"
#include "Tune.h"
#include "Hands.h"
#include "Locomotion.h"
#include "Npcs.h"
#include "Pointer.h"
#include "ServerMadeRules.h"
#include "Spawns.h"
#include "Appearance.h"
#include "Quests.h"
#include "Brawl.h"
#include "BrawlFeel.h"
#include "KnockProbe.h"
#include "StealAlarm.h"
#include "TrespassAlarm.h"
#include "EngineBarks.h"
#include "Pickpocket.h"
#include "BrawlBodies.h"
#include "Story.h"
#include "Vote.h"
#include "Arbitration.h"
#include "MenuHands.h"
#include "Talk.h"
#include "Coop.h"
#include "Corpses.h"
#include "Grudges.h"
#include "Clock.h"
#include "Travel.h"
#include "StatePipe.h"
#include "DeathRelay.h"
#include "Harm.h"
#include "Party.h"
#include "Dm.h"
#include "Doors.h"
#include "Errands.h"
#include "Loadouts.h"
#include "Grants.h"
#include "Gates.h"
#include "Gifts.h"
#include "QuestCarry.h"
#include "Loot.h"
#include "Gym.h"
#include "Watchdog.h"
#include "Trace.h"
#include "Sim.h"
#include "ConsoleQueue.h"
#include "MainThread.h"
#include "MenuPauseRules.h"
#include "Menus.h"
#include "LeveledPick.h"
#include "NameGuard.h"
#include "PathGuard.h"
#include "MoveDiagGuard.h"
#include "RoomAttachGuard.h"
#include "LightGuard.h"
#include "Unresolved.h"

#include <tlhelp32.h>

#include <atomic>
#include <fstream>
#include <functional>
#include <map>
#include <mutex>
#include <set>
#include <sstream>
#include <thread>

extern "C" IMAGE_DOS_HEADER __ImageBase;

namespace
{
	// Appends a step marker next to the game exe, independent of spdlog/SKSE logging, so a
	// failure during SKSE::Init or SetupLog still leaves evidence (used by the Linux harness).
	void BootTrace(std::string_view a_step)
	{
		std::ofstream out("ShieldKin-boot.txt", std::ios::app);
		out << a_step << '\n';
	}

	// First-chance fault reporter active only during Load: records code, address and
	// module+offset (fed straight into tools/re/ghidra-chunk.sh).
	LONG CALLBACK BootFaultHandler(EXCEPTION_POINTERS* a_info)
	{
		const auto* rec = a_info->ExceptionRecord;
		if (rec->ExceptionCode == 0x406D1388 || rec->ExceptionCode == 0x6BA || rec->ExceptionCode < 0x80000000) {
			return EXCEPTION_CONTINUE_SEARCH;  // thread naming, RPC noise, informational
		}
		char       moduleName[MAX_PATH]{};
		HMODULE    module{};
		const auto addr = reinterpret_cast<std::uintptr_t>(rec->ExceptionAddress);
		std::uintptr_t offset{};
		if (GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
				reinterpret_cast<LPCSTR>(rec->ExceptionAddress), &module)) {
			GetModuleFileNameA(module, moduleName, MAX_PATH);
			offset = addr - reinterpret_cast<std::uintptr_t>(module);
		}
		BootTrace(std::format("fault: code={:#x} addr={:#x} module={} +{:#x} access={}:{:#x}",
			rec->ExceptionCode, addr, moduleName, offset,
			rec->NumberParameters > 0 ? rec->ExceptionInformation[0] : 0,
			rec->NumberParameters > 1 ? rec->ExceptionInformation[1] : 0));
		return EXCEPTION_CONTINUE_SEARCH;
	}

	std::string ModuleOffset(const void* a_addr)
	{
		HMODULE module{};
		char    name[MAX_PATH]{};
		if (!GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
				static_cast<LPCSTR>(a_addr), &module)) {
			return std::format("{:#x}", reinterpret_cast<std::uintptr_t>(a_addr));
		}
		GetModuleFileNameA(module, name, MAX_PATH);
		const std::string_view path{ name };
		const auto             base = path.substr(path.find_last_of("\\/") + 1);
		return std::format("{}+{:#x}", base, reinterpret_cast<std::uintptr_t>(a_addr) - reinterpret_cast<std::uintptr_t>(module));
	}

	// Last-chance crash reporter (stands in for Crash Logger, which hangs at load under Proton).
	LONG WINAPI CrashFilter(EXCEPTION_POINTERS* a_info)
	{
		const auto*   rec = a_info->ExceptionRecord;
		std::ofstream out("ShieldKin-crash.txt", std::ios::app);
		out << std::format("crash: code={:#x} at {}\n", rec->ExceptionCode, ModuleOffset(rec->ExceptionAddress));
		void*      frames[32]{};
		const auto n = CaptureStackBackTrace(0, 32, frames, nullptr);
		for (USHORT i = 0; i < n; ++i) {
			out << std::format("  #{:02} {}\n", i, ModuleOffset(frames[i]));
		}
		return EXCEPTION_CONTINUE_SEARCH;
	}

	void OnProcessExit()
	{
		shieldkin::net::Shutdown();
		BootTrace("process exiting normally");
	}

	// Records the throw-site stack of C++ exceptions raised from this DLL (MSVC code 0xE06D7363,
	// param[3] = image base of the thrower). First 5 per run; offsets symbolize against ShieldKin.pdb.
	LONG CALLBACK CxxThrowReporter(EXCEPTION_POINTERS* a_info)
	{
		static std::atomic<int> reported{ 0 };
		const auto*             rec = a_info->ExceptionRecord;
		if (rec->ExceptionCode != 0xE06D7363 || rec->NumberParameters < 4 ||
			rec->ExceptionInformation[3] != reinterpret_cast<ULONG_PTR>(&__ImageBase) || reported.fetch_add(1) >= 5) {
			return EXCEPTION_CONTINUE_SEARCH;
		}
		std::ofstream out("ShieldKin-crash.txt", std::ios::app);
		out << std::format("cxx-throw on thread {}:\n", GetCurrentThreadId());
		void*      frames[32]{};
		const auto n = CaptureStackBackTrace(0, 32, frames, nullptr);
		for (USHORT i = 0; i < n; ++i) {
			out << std::format("  #{:02} {}\n", i, ModuleOffset(frames[i]));
		}
		return EXCEPTION_CONTINUE_SEARCH;
	}

	// Bounds the time of an abrupt exit (TerminateProcess bypasses the crash filter and atexit).
	// Plain Win32 thread + Sleep: an exception escaping a std::thread calls std::terminate,
	// which is exactly the kind of silent exit this is meant to diagnose.
	DWORD WINAPI HeartbeatThread(LPVOID)
	{
		for (int i = 5;; i += 5) {
			Sleep(5000);
			try {
				BootTrace(std::format("alive {}s", i));
			} catch (const std::exception& e) {
				OutputDebugStringA(e.what());
			} catch (...) {
			}
		}
	}

	void StartHeartbeat()
	{
		if (const auto h = CreateThread(nullptr, 0, HeartbeatThread, nullptr, 0, nullptr)) {
			CloseHandle(h);
		}
	}
}

void SetupLog()
{
	auto logsFolder = logger::log_directory();
	if (!logsFolder) {
		util::report_and_fail("SKSE log_directory not provided, logs can't be written");
	}

	const auto* plugin = SKSE::PluginDeclaration::GetSingleton();
	const auto  logName = plugin ? std::string{ plugin->GetName() } + ".log" : "Plugin.log";  // each game's own prefix has its own
	auto        logPath = *logsFolder / logName;

	auto                          fileSink = std::make_shared<spdlog::sinks::basic_file_sink_mt>(logPath.string(), true);
	std::vector<spdlog::sink_ptr> sinks{ fileSink };
	if (IsDebuggerPresent()) {
		sinks.push_back(std::make_shared<spdlog::sinks::msvc_sink_mt>());
	}

	auto spdlogger = std::make_shared<spdlog::logger>("global", sinks.begin(), sinks.end());
	spdlog::set_default_logger(std::move(spdlogger));
	spdlog::set_pattern("[%H:%M:%S.%e] [%l] [%s:%#] %v");
#ifdef NDEBUG
	spdlog::set_level(spdlog::level::info);
#else
	spdlog::set_level(spdlog::level::trace);
#endif
	spdlog::flush_on(spdlog::level::info);
}

// Dev console bridge ([Dev] RemoteConsole=1): commands appended to Data/SKSE/Plugins/ShieldKin-cmd.txt
// (one per line, written over SSH by `sk console`) run on the game thread within ~0.5 s. A test player started
// beside the headset's game (SHIELDKIN_NAME) reads its own ShieldKin-cmd-<name>.txt, so each game gets its own.
// Runs a console command on the game thread. Every failure is logged (silent failures hid an
// address-library bug once already).
// One binary for testing and for players (r910). The test harness's hooks are in EVERY build and off unless the settings file
// turns them on; the release settings file has none of these keys, and they are documented as for testing only:
//   [Dev] RemoteConsole=1                  the console bridge (below), and with it the bots' attack driver and fight senses
//   [Test] AutoCOC=<cell> / AutoNewGame=1  from the main menu, once (also the SHIELDKIN_COC environment variable)
// None of them gives a game any say: each does what a player can already do at the game's own console or its menus, in
// that player's own game, and the server decides every shared outcome whatever a game sends (the plugin is open source, so
// leaving code out of a build was never what stopped a modified game). What stays out of a release build at compile time
// (SHIELDKIN_DEV): the voice-notes button (it signals a recorder), the combat-parity recorder (combatfx), the staged battle
// (it spawns its own armies) and the ragdoll feel logger and launch watch.
constexpr bool kDevBuild = SHIELDKIN_DEV;
std::atomic<bool> g_testBridge{ false };  // the console bridge was switched on in this game's settings file

void RunConsoleNow(const std::string& a_cmd)
{
	auto [factories, initialized] = shieldkin::FormFactories();
	auto* factory = shieldkin::FormFactoryByType(RE::FormType::Script);
	if (!factory) {
		logger::error("console: no Script form factory (initialized={}) for '{}'", initialized, a_cmd);
		return;
	}
	auto* script = static_cast<RE::Script*>(factory->Create());
	if (!script) {
		logger::error("console: Script factory returned null for '{}'", a_cmd);
		return;
	}
	script->SetCommand(a_cmd);
	script->CompileAndRun(RE::PlayerCharacter::GetSingleton());
	delete script;
	logger::info("console: ran '{}'", a_cmd);
}

// Native dev commands (prefixed "!"): "!close <MenuName>" hides a menu (e.g. a stuck CalibrationOptionMenu).
// Runs a console command with a_ref selected (e.g. "MoveTo <id>" on the player).
void RunConsoleOn(RE::TESObjectREFR* a_ref, const std::string& a_cmd)
{
	auto* factory = shieldkin::FormFactoryByType(RE::FormType::Script);
	if (auto* script = factory ? static_cast<RE::Script*>(factory->Create()) : nullptr) {
		script->SetCommand(a_cmd);
		script->CompileAndRun(a_ref);
		delete script;
	}
}

void PressNewGameUntilLoading();

bool RunNativeNow(const std::string& a_cmd)
{
	if (shieldkin::battle::Command(a_cmd) || shieldkin::combatfx::Command(a_cmd) || shieldkin::attack::Command(a_cmd) || shieldkin::dm::Command(a_cmd) || shieldkin::drive::Command(a_cmd)) {
		return true;
	}
	if (shieldkin::brawl::Command(a_cmd) || shieldkin::brawl::feel::Command(a_cmd) || shieldkin::brawl::bodies::Command(a_cmd) || shieldkin::knockprobe::Command(a_cmd)) {  // dev: !brawl [off|on|max <n>|probe], !feel start|mark|stop
		return true;
	}
	if (shieldkin::trace::Command(a_cmd)) {  // dev: !trace on|off: the Gym Gallery recorder (Trace.h)
		return true;
	}
	if (shieldkin::coop::Command(a_cmd) || shieldkin::grudges::Command(a_cmd)) {  // dev: !give, !coop, !revive, !downme
		return true;
	}
	if (a_cmd == "!talk") {  // dev: server-decided dialogue counters
		logger::info("console: {}", shieldkin::talk::Summary());
		return true;
	}
	if (a_cmd == "!menuhands") {  // dev: hands in menus (HandsInMenus) state and counters
		logger::info("console: {}", shieldkin::menuhands::Summary());
		return true;
	}
	if (a_cmd == "!arb") {  // dev: interaction arbitration counters
		logger::info("console: {}", shieldkin::arbitration::Summary());
		return true;
	}
	if (a_cmd == "!loot") {  // dev: the party gold share and the Unique-ish list
		logger::info("console: {}", shieldkin::loot::Summary());
		return true;
	}
	if (a_cmd.rfind("!swf", 0) == 0) {  // dev: dump the top quad menu's display list
		shieldkin::pointer::DumpSwf(a_cmd.size() > 5 ? std::atoi(a_cmd.c_str() + 5) : 3);
		return true;
	}
	if (a_cmd.rfind("!call ", 0) == 0) {  // dev: a party call, as a bot's brain makes one ("!call wait", "!call target 0001ABCD")
		std::string       name;
		std::uint32_t     target = 0;
		std::stringstream ss(a_cmd.substr(6));
		ss >> name >> std::hex >> target;
		shieldkin::party::Say(name, target);
		return true;
	}
	if (a_cmd.rfind("!kill ", 0) == 0) {  // dev: kill an actor by form id (Guardian tests)
		if (auto* a = RE::TESForm::LookupByID<RE::Actor>(static_cast<RE::FormID>(std::strtoul(a_cmd.c_str() + 6, nullptr, 16)))) {
			a->KillImmediate();
			logger::info("console: killed {} ({:08X})", a->GetName(), a->GetFormID());
		}
		return true;
	}
	if (a_cmd.rfind("!story", 0) == 0) {  // dev: shared-story / Guardian summary, or "!story <formid>"
		const RE::FormID id = a_cmd.size() > 7 ? static_cast<RE::FormID>(std::strtoul(a_cmd.c_str() + 7, nullptr, 16)) : 0;
		logger::info("console: story: {}", shieldkin::story::Summary(id));
		return true;
	}
	if (a_cmd.rfind("!scenes ", 0) == 0) {  // dev: a quest's scenes: playing, flags, actor aliases and who fills them
		const auto qid = static_cast<RE::FormID>(std::strtoul(a_cmd.c_str() + 8, nullptr, 16));
		auto*      quest = RE::TESForm::LookupByID<RE::TESQuest>(qid);
		std::string executed, waiting;
		if (quest && quest->executedStages) {
			for (const auto& st : *quest->executedStages) {
				executed += std::format(" {}", st.data.index);
			}
		}
		if (quest && quest->waitingStages) {
			for (auto* st : *quest->waitingStages) {
				waiting += st ? std::format(" {}", st->data.index) : std::string(" ?");
			}
		}
		logger::info("console: scenes of {:08X}: running {}, stage {}; starting {}, stopping {}, already run {}; executed:{}; waiting:{}", qid, quest && quest->IsRunning(), quest ? quest->GetCurrentStageID() : 0,
			quest && quest->IsStarting(), quest && quest->IsStopping(), quest && quest->alreadyRun, executed, waiting);
		for (auto* sc : RE::TESDataHandler::GetSingleton()->GetFormArray<RE::BGSScene>()) {
			if (!sc || !sc->parentQuest || sc->parentQuest->GetFormID() != qid) {
				continue;
			}
			std::string who;
			for (auto id : sc->actors) {
				RE::Actor* a = nullptr;
				for (std::uint32_t k = 0; quest && k < quest->aliases.size(); ++k) {
					if (auto* al = quest->aliases[k]; al && al->aliasID == id && al->GetTypeString() == "Ref") {
						a = static_cast<RE::BGSRefAlias*>(al)->GetActorReference();
					}
				}
				who += std::format(" {}={:08X}", id, a ? a->GetFormID() : 0);
			}
			logger::info("console:   scene {:08X} playing={} phase={} flags={:X} phases={} actors:{}", sc->GetFormID(), sc->isPlaying,
				static_cast<int>(sc->currentPhaseIndex) - 1, sc->flags.underlying(), sc->phases.size(), who);
		}
		return true;
	}
	if (a_cmd.rfind("!actor ", 0) == 0) {  // dev: an actor's state (why a scene might wait on it)
		const auto id = static_cast<RE::FormID>(std::strtoul(a_cmd.c_str() + 7, nullptr, 16));
		auto*      a = RE::TESForm::LookupByID<RE::Actor>(id);
		auto*      p = RE::PlayerCharacter::GetSingleton();
		if (!a) {
			logger::info("console: actor {:08X}: not an actor here", id);
			return true;
		}
		auto* pkg = a->GetCurrentPackage();
		logger::info("console: actor {:08X} '{}': race={:08X} female={} disabled={} dead={} 3d={} pos=({:.0f},{:.0f},{:.0f}) dist-to-player={:.0f} package={:08X} cell={:08X}", id, a->GetName(),
			a->GetRace() ? a->GetRace()->GetFormID() : 0, a->GetActorBase() && a->GetActorBase()->IsFemale(), a->IsDisabled(), a->IsDead(), a->Is3DLoaded(), a->GetPositionX(), a->GetPositionY(), a->GetPositionZ(), p ? a->GetPosition().GetDistance(p->GetPosition()) : -1.0f,
			pkg ? pkg->GetFormID() : 0, a->GetParentCell() ? a->GetParentCell()->GetFormID() : 0);
		return true;
	}
	if (a_cmd == "!mirror") {  // dev: an NPC with your own character's look, in front of you (appearance sync check)
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* base = shieldkin::appearance::MakeBase(shieldkin::appearance::Capture(), "Mirror");
		auto  ref = (player && base) ? player->PlaceObjectAtMe(base, true) : RE::NiPointer<RE::TESObjectREFR>{};
		if (ref) {
			const float a = player->GetAngleZ();
			ref->SetPosition(player->GetPosition() + RE::NiPoint3{ 120.0f * std::sin(a), 120.0f * std::cos(a), 0.0f });
		}
		logger::info("console: mirror {:08X} from base {:08X}", ref ? ref->GetFormID() : 0, base ? base->GetFormID() : 0);
		return true;
	}
	if (a_cmd.rfind("!ref ", 0) == 0) {  // dev: references' state (enabled, open, loaded), as this game has them
		std::istringstream in(a_cmd.substr(5));
		std::string        tok, out = "console: ref";
		while (in >> tok) {
			auto* r = RE::TESForm::LookupByID<RE::TESObjectREFR>(static_cast<RE::FormID>(std::strtoul(tok.c_str(), nullptr, 16)));
			if (!r) {
				out += std::format(" {}=none", tok);
				continue;
			}
			out += std::format(" {:08X}=({}{} 3d={} at {:.0f},{:.0f},{:.0f})", r->GetFormID(), r->IsDisabled() ? "disabled" : "enabled",
				RE::BGSOpenCloseForm::GetOpenState(r) == RE::BGSOpenCloseForm::OPEN_STATE::kOpen ? " open" : "",
				r->Is3DLoaded(), r->GetPositionX(), r->GetPositionY(), r->GetPositionZ());
		}
		logger::info("{}", out);
		return true;
	}
	if (a_cmd.rfind("!rel ", 0) == 0) {  // dev: actors' positions in a reference's own frame (x right, y forward, z up): seat layouts
		std::istringstream in(a_cmd.substr(5));
		std::string        tok;
		in >> tok;
		auto* ref = RE::TESForm::LookupByID<RE::TESObjectREFR>(static_cast<RE::FormID>(std::strtoul(tok.c_str(), nullptr, 16)));
		if (!ref) {
			return true;
		}
		const float a = ref->GetAngleZ();
		const auto  local = [&](RE::TESObjectREFR* r) {
			const auto d = r->GetPosition() - ref->GetPosition();
			return RE::NiPoint3{ d.x * std::cos(a) - d.y * std::sin(a), d.x * std::sin(a) + d.y * std::cos(a), d.z };
		};
		std::string out = std::format("console: rel {:08X}:", ref->GetFormID());
		std::vector<RE::FormID> ids{ 0x14 };
		while (in >> tok) {
			ids.push_back(static_cast<RE::FormID>(std::strtoul(tok.c_str(), nullptr, 16)));
		}
		for (auto id : ids) {
			auto* r = id == 0x14 ? RE::PlayerCharacter::GetSingleton() : RE::TESForm::LookupByID<RE::TESObjectREFR>(id);
			if (r) {
				const auto p = local(r);
				out += std::format(" {:08X}=({:.0f},{:.0f},{:.0f})", id, p.x, p.y, p.z);
			}
		}
		logger::info("{}", out);
		return true;
	}
	// "!pick": the activate pick as the game has it now (docs/re/INTERACTION.md): CrosshairPickData's target per VR
	// device (0 left wand, 1 right wand, 2 HMD) with its hit distance (+0x68) and point, each device's ray as
	// PickCrosshairReference (+0x6D2A30) casts it (a wand: PrimaryMagicAimNode / SecondaryMagicAimNode, or the drawn
	// weapon's offset node, origin = its world translate, direction = its world Y axis; the HMD: HmdNode, its X axis is
	// the camera's view, origin the camera), the player's feet and the character controller's shape.
	if (a_cmd == "!pick") {
		auto*       player = RE::PlayerCharacter::GetSingleton();
		auto*       vr = player ? player->GetVRNodeData() : nullptr;
		const auto* pick = RE::CrosshairPickData::GetSingleton();
		if (!player || !vr || !pick) {
			return true;
		}
		const auto  v3 = [](const RE::NiPoint3& p) { return std::format("[{:.1f},{:.1f},{:.1f}]", p.x, p.y, p.z); };
		const auto  col = [](const RE::NiAVObject* n, int c) { const auto& r = n->world.rotate; return RE::NiPoint3{ r.entry[0][c], r.entry[1][c], r.entry[2][c] }; };
		const auto  node = [&](const char* nm, RE::NiAVObject* n) {
            return n ? std::format("\"{}\":{{\"p\":{},\"x\":{},\"y\":{},\"z\":{}}}", nm, v3(n->world.translate), v3(col(n, 0)), v3(col(n, 1)), v3(col(n, 2)))
                     : std::format("\"{}\":null", nm);
		};
		const auto* raw = reinterpret_cast<const std::uint8_t*>(pick);
		std::string out = std::format("console: pick {{\"feet\":{},\"angleZ\":{:.4f}", v3(player->GetPosition()), player->GetAngleZ());
		for (int d = 0; d < 3; ++d) {
			auto        t = pick->target[d].get();
			auto        ta = pick->targetActor[d].get();
			const float dist = *reinterpret_cast<const float*>(raw + 0x68 + 4 * d);
			out += std::format(",\"dev{}\":{{\"target\":\"{:08X}\",\"name\":\"{}\",\"type\":{},\"actor\":\"{:08X}\",\"dist\":{:.1f},\"hit\":{}}}", d,
				t ? t->GetFormID() : 0, t ? t->GetName() : "", t && t->GetBaseObject() ? static_cast<int>(t->GetBaseObject()->GetFormType()) : -1,
				ta ? ta->GetFormID() : 0, dist, v3(pick->collisionPoint[d]));
		}
		out += "," + node("RightWandNode", vr->RightWandNode.get()) + "," + node("PrimaryMagicAimNode", vr->PrimaryMagicAimNode.get()) + "," +
		       node("LeftWandNode", vr->LeftWandNode.get()) + "," + node("SecondaryMagicAimNode", vr->SecondaryMagicAimNode.get()) + "," +
		       node("HmdNode", vr->HmdNode.get()) + "," + node("UprightHmdNode", vr->UprightHmdNode.get());
		if (auto* cc = player->GetCharController()) {
			out += std::format(",\"cc\":{{\"radius\":{:.3f},\"height\":{:.3f},\"scale\":{:.3f},\"gravity\":{:.3f},\"jumpHeight\":{:.3f},\"flags\":{},\"speedPct\":{:.3f},\"actorHeight\":{:.3f},\"state\":{}}}",
				cc->radius, cc->height, cc->scale, cc->gravity, cc->jumpHeight, cc->flags.underlying(), cc->speedPct, cc->actorHeight,
				static_cast<int>(cc->context.currentState));
		}
		logger::info("{}}}", out);
		return true;
	}
	if (a_cmd.rfind("!corpse ", 0) == 0) {  // dev and bots: an actor's state as the activate pick sees it (a body nobody's pick lands on)
		shieldkin::npcs::LogCorpse(static_cast<RE::FormID>(std::strtoul(a_cmd.c_str() + 8, nullptr, 16)), "asked");
		return true;
	}
	if (a_cmd == "!state") {  // dev: the state-change pipeline's counters
		logger::info("console: {}", shieldkin::statepipe::Summary());
		return true;
	}
	if (a_cmd == "!doors") {  // dev: shared doors/locks/puzzles and party travel
		logger::info("console: {}", shieldkin::doors::Summary());
		return true;
	}
	if (a_cmd.rfind("!activate ", 0) == 0) {  // dev: "!activate <ref>": our player uses it, as a press of the use button would
		const auto id = static_cast<RE::FormID>(std::strtoul(a_cmd.c_str() + 10, nullptr, 16));
		auto*      r = shieldkin::servermade::Made(id) ? shieldkin::spawns::RefOf(id) : RE::TESForm::LookupByID<RE::TESObjectREFR>(id);  // (r1015: a server-made one by its NetId)
		logger::info("console: activate {}: {}", a_cmd.substr(10), r ? (r->ActivateRef(RE::PlayerCharacter::GetSingleton(), 0, nullptr, 1, false) ? "done" : "refused") : "no such reference");
		return true;
	}
	if (a_cmd.rfind("!follow ", 0) == 0) {  // dev: "!follow <load door>": the party follows as if we'd just gone through it
		shieldkin::doors::FollowNow(static_cast<std::uint32_t>(std::strtoul(a_cmd.c_str() + 8, nullptr, 16)));
		return true;
	}
	if (a_cmd == "!bodies off" || a_cmd == "!bodies on") {  // dev: no other players' bodies while a fixture saves (they came back with the save, and its load crashed)
		shieldkin::avatars::Hold(a_cmd == "!bodies off");
		logger::info("console: bodies {}", a_cmd.substr(8));
		return true;
	}
	if (a_cmd.rfind("!hang ", 0) == 0) {  // dev: "!hang <s>": the game thread sleeps that long (tries the hang watchdog)
		const auto secs = (std::min)(120ul, std::strtoul(a_cmd.c_str() + 6, nullptr, 10));
		logger::info("console: game thread sleeping {} s", secs);
		shieldkin::watchdog::Where("console: !hang");
		Sleep(static_cast<DWORD>(secs * 1000));
		return true;
	}
	if (a_cmd == "!quests") {  // dev: server-run quests: commands run/failed, stages applied, fragments not run here
		logger::info("console: quests: {}", shieldkin::quests::Summary());
		return true;
	}
	if (a_cmd == "!loadout" || a_cmd.rfind("!loadout ", 0) == 0) {  // dev and bots: loadouts (client/src/Loadouts.h)
		return shieldkin::loadouts::Dev(a_cmd.size() > 9 ? a_cmd.substr(9) : std::string());
	}
	if (a_cmd == "!errands" || a_cmd.rfind("!errands ", 0) == 0) {  // dev: Errand Skip: settings, offers, skips, the cooldown left; stat/globals/quest
		shieldkin::errands::Dev(a_cmd.size() > 9 ? a_cmd.substr(9) : std::string());
		return true;
	}
	if (a_cmd == "!clock" || a_cmd.rfind("!clock ", 0) == 0) {  // dev: the world clock: summary; desync weather (a gym fixture)
		return shieldkin::clock::Dev(a_cmd.size() > 7 ? a_cmd.substr(7) : std::string());
	}
	if (a_cmd.rfind("!gym ", 0) == 0) {  // dev: the Interaction Gym's watch lists and fixtures (client/src/Gym.h)
		return shieldkin::gym::Dev(a_cmd.substr(5));
	}
	if (a_cmd == "!grants" || a_cmd.rfind("!grants ", 0) == 0) {  // dev: story grants: summary; words; held; stage <quest> <n>
		shieldkin::grants::Dev(a_cmd.size() > 8 ? a_cmd.substr(8) : std::string());
		return true;
	}
	if (a_cmd == "!controls") {  // dev: what the player can do (controls, restraint, seat/spot holds): why it can't move
		logger::info("console: controls: {}", shieldkin::quests::ControlsState());
		return true;
	}
	if (a_cmd.rfind("!anim ", 0) == 0) {  // dev: !anim <ref> <event>: an animation graph event to a reference (did its graph take it?)
		std::istringstream in(a_cmd.substr(6));
		std::string        id, ev;
		in >> id >> ev;
		auto* r = RE::TESForm::LookupByID<RE::TESObjectREFR>(static_cast<RE::FormID>(std::strtoul(id.c_str(), nullptr, 16)));
		logger::info("console: anim {} '{}': {}", id, ev, r ? (r->NotifyAnimationGraph(ev) ? "taken" : "not taken") : "no such reference");
		return true;
	}
	// "!papyrus <Class.Method> <target hex|0> [args]": any native, run as the server's commands run (ints, floats
	// with a '.', true/false, <hex> forms, anything else a string).
	if (a_cmd.rfind("!papyrus ", 0) == 0) {
		std::istringstream  in(a_cmd.substr(9));
		sk::net::EngineCmd  c;
		std::string         target, tok;
		in >> c.native >> target;
		c.target = static_cast<std::uint32_t>(std::strtoul(target.c_str(), nullptr, 16));
		while (in >> tok) {
			sk::net::CmdArg a;
			using K = sk::net::CmdArg::Kind;
			if (tok == "true" || tok == "false") {
				a.kind = K::kBool, a.i = tok == "true";
			} else if (tok.size() > 2 && tok.front() == '<' && tok.back() == '>') {
				a.kind = K::kForm, a.form = static_cast<std::uint32_t>(std::strtoul(tok.c_str() + 1, nullptr, 16));
			} else if (tok.find_first_not_of("-0123456789") == std::string::npos) {
				a.kind = K::kInt, a.i = std::atoi(tok.c_str());
			} else if (tok.find_first_not_of("-0123456789.") == std::string::npos) {
				a.kind = K::kFloat, a.f = std::strtof(tok.c_str(), nullptr);
			} else {
				a.kind = K::kString, a.str = tok;
			}
			c.args.push_back(std::move(a));
		}
		// (the server's fights) StartCombat, StopCombat and Kill on an actor: the server's to decide, so a request (fights.rs)
		if (shieldkin::fights::On() && (c.native == "Actor.StartCombat" || c.native == "Actor.StopCombat" || c.native == "Actor.Kill") && c.target != 0) {
			const auto who = [](const std::vector<sk::net::CmdArg>& a_args) -> std::string {
				if (a_args.empty() || a_args[0].kind != sk::net::CmdArg::Kind::kForm || a_args[0].form == 0) {
					return "-";
				}
				return a_args[0].form == 0x14 ? std::string("p0") : std::format("{:08X}", a_args[0].form);
			};
			auto*       a = shieldkin::servermade::Made(c.target) ? shieldkin::spawns::Lookup(c.target) : RE::TESForm::LookupByID<RE::Actor>(shieldkin::quests::ToLocal(c.target));
			auto*       base = a ? a->GetActorBase() : nullptr;
			const auto  npc = std::format("{:08X}", c.target);
			if (c.native == "Actor.StartCombat") {
				shieldkin::fights::Request("start", std::format("{} {:08X} {}", npc, base ? shieldkin::quests::ToServer(base->GetFormID()) : 0u, who(c.args)));
			} else if (c.native == "Actor.StopCombat") {
				shieldkin::fights::Request("stop", npc);
			} else {
				shieldkin::fights::Request("kill", std::format("{} {}", npc, who(c.args)));
			}
			logger::info("console: papyrus {} on {:08X}: the server's fight, asked", c.native, c.target);
			return true;
		}
		logger::info("console: papyrus {} on {:08X} ({} args) queued", c.native, c.target, c.args.size());
		shieldkin::quests::OnCommand(std::move(c));
		return true;
	}
	if (a_cmd.rfind("!fight ", 0) == 0) {  // dev: "!fight <request> <args>": a request to the server's fights as is (spawn <base>, start, stop, kill)
		const auto rest = a_cmd.substr(7);
		const auto sp = rest.find(' ');
		if (!shieldkin::fights::On()) {
			logger::info("console: fight: the server does not run fights (--server-combat)");
		} else {
			shieldkin::fights::Request(rest.substr(0, sp), sp == std::string::npos ? std::string() : rest.substr(sp + 1));
		}
		return true;
	}
	if (a_cmd.rfind("!offend ", 0) == 0) {  // dev (r1015): "!offend <server id hex>": the gesture at that NPC (a NetId too)
		shieldkin::gestures::OffendId(static_cast<std::uint32_t>(std::strtoul(a_cmd.c_str() + 8, nullptr, 16)));
		return true;
	}
	if (a_cmd == "!offend") {  // dev: provoke whoever's in front (gesture reaction path)
		shieldkin::gestures::OffendAhead();
		return true;
	}
	if (a_cmd.rfind("!clicktext ", 0) == 0) {  // dev: point at the menu element reading <text> and click it, as a person would
		const std::string text = a_cmd.substr(11);
		SKSE::GetTaskInterface()->AddUITask([text] {
			shieldkin::mainthread::Probe("console.clicktext (UI task)");
			if (!shieldkin::pointer::ClickText(text)) {
				logger::warn("console: no '{}' showing", text);
			}
		});
		return true;
	}
	if (a_cmd.rfind("!map ", 0) == 0) {  // dev: !map <user event>: its key on each input device (gameplay)
		const std::string ev = a_cmd.substr(5);
		auto*             cm = RE::ControlMap::GetSingleton();
		std::string       keys;
		for (std::uint32_t d = 0; d < RE::ControlMap::InputContext::GetNumDeviceMappings(); ++d) {
			keys += std::format("{}:{:#x} ", d, cm->GetMappedKey(ev, static_cast<RE::INPUT_DEVICE>(d)));
		}
		logger::info("console: map {}: {}", ev, keys);
		return true;
	}
	if (a_cmd.rfind("!var ", 0) == 0) {  // dev: !var <menu> <path>: a Flash variable in that menu's movie
		const auto sp = a_cmd.find(' ', 5);
		const std::string menuName = a_cmd.substr(5, sp - 5), path = sp == std::string::npos ? "" : a_cmd.substr(sp + 1);
		SKSE::GetTaskInterface()->AddUITask([menuName, path] {
			shieldkin::mainthread::Probe("console.var (UI task)");
			auto menu = RE::UI::GetSingleton()->GetMenu(menuName);
			RE::GFxValue v;
			if (!menu || !menu->uiMovie || !menu->uiMovie->GetVariable(&v, path.c_str())) {
				logger::info("console: var {} {}: none", menuName, path);
			} else if (v.IsNumber()) {
				logger::info("console: var {} {} = {}", menuName, path, v.GetNumber());
			} else if (v.IsString()) {
				logger::info("console: var {} {} = '{}'", menuName, path, v.GetString());
			} else {
				logger::info("console: var {} {} = ({}{})", menuName, path, v.IsBool() ? (v.GetBool() ? "true" : "false") : "type ", v.IsBool() ? "" : std::to_string(static_cast<int>(v.GetType())));
			}
		});
		return true;
	}
	if (a_cmd == "!newgame") {  // the gym runner (player-bot.sh): New Game from the main menu, through its own StartNewGame (newgame::Thunk)
		logger::info("console: !newgame: pressing New Game until the game loads");
		std::thread([] { PressNewGameUntilLoading(); }).detach();
		return true;
	}
	if (a_cmd == "!click") {  // dev: click at the pointer (or pointer.forceU/V)
		shieldkin::pointer::Click();
		return true;
	}
	// "!camat x y z": put the player (the camera) at an exact spot. Console setpos doesn't stick for
	// the VR player; MoveTo to a marker placed there does.
	if (a_cmd.rfind("!camat ", 0) == 0) {
		std::istringstream in(a_cmd.substr(7));
		float              x = 0, y = 0, z = 0;
		in >> x >> y >> z;
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* marker = RE::TESForm::LookupByID<RE::TESBoundObject>(0x0000003B);  // XMarker
		if (player && marker) {
			if (auto ref = player->PlaceObjectAtMe(marker, false)) {
				ref->SetPosition(RE::NiPoint3{ x, y, z });
				RunConsoleOn(player, std::format("MoveTo {:08X}", ref->GetFormID()));
				logger::info("console: camera to ({:.0f},{:.0f},{:.0f}) via marker {:08X}", x, y, z, ref->GetFormID());
			}
		}
		return true;
	}
	// "!camlook [dist]": put the camera dist units back from the centre of the replicated actors,
	// along the way the headset already faces (VR heading can't be set), so the action is in view.
	if (a_cmd.rfind("!camlook", 0) == 0) {
		const float dist = a_cmd.size() > 9 ? std::strtof(a_cmd.c_str() + 9, nullptr) : 1400.0f;
		auto*       player = RE::PlayerCharacter::GetSingleton();
		auto*       vr = player ? player->GetVRNodeData() : nullptr;
		auto        centre = shieldkin::spawns::Centroid();
		auto*       marker = RE::TESForm::LookupByID<RE::TESBoundObject>(0x0000003B);
		if (!vr || !vr->UprightHmdNode || !centre || !marker) {
			logger::warn("console: !camlook: nothing to look at");
			return true;
		}
		const auto& r = vr->UprightHmdNode->world.rotate;
		RE::NiPoint3 fwd{ r.entry[0][1], r.entry[1][1], 0.0f };
		fwd.Unitize();
		if (auto ref = player->PlaceObjectAtMe(marker, false)) {
			ref->SetPosition(RE::NiPoint3{ centre->x - fwd.x * dist, centre->y - fwd.y * dist, centre->z });
			RunConsoleOn(player, std::format("MoveTo {:08X}", ref->GetFormID()));
			logger::info("console: camera {:.0f} units from the action at ({:.0f},{:.0f})", dist, centre->x, centre->y);
		}
		return true;
	}
	// "!quad": pointer recon - the VR UI quad's transform/size, the HMD and wands in quad space, and
	// every open menu's movie viewport.
	if (a_cmd == "!quad") {
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* vr = player ? player->GetVRNodeData() : nullptr;
		if (!vr) {
			return true;
		}
		auto dump = [](const char* name, RE::NiAVObject* n) {
			if (!n) {
				logger::info("quad: {} = null", name);
				return;
			}
			const auto& w = n->world;
			logger::info("quad: {} pos=({:.1f},{:.1f},{:.1f}) scale={:.3f} bound r={:.1f} c=({:.1f},{:.1f},{:.1f}) culled={} rot=[{:.2f} {:.2f} {:.2f}|{:.2f} {:.2f} {:.2f}|{:.2f} {:.2f} {:.2f}]",
				name, w.translate.x, w.translate.y, w.translate.z, w.scale, n->worldBound.radius, n->worldBound.center.x,
				n->worldBound.center.y, n->worldBound.center.z, n->GetAppCulled(), w.rotate.entry[0][0], w.rotate.entry[0][1],
				w.rotate.entry[0][2], w.rotate.entry[1][0], w.rotate.entry[1][1], w.rotate.entry[1][2], w.rotate.entry[2][0],
				w.rotate.entry[2][1], w.rotate.entry[2][2]);
		};
		dump("uiNode", vr->uiNode.get());
		dump("InWorldUIQuadGeo", vr->InWorldUIQuadGeo.get());
		dump("UIPointerNode", vr->UIPointerNode.get());
		dump("UIPointerGeo", vr->UIPointerGeo.get());
		dump("RightWandNode", vr->RightWandNode.get());
		dump("UprightHmdNode", vr->UprightHmdNode.get());
		if (auto* q = vr->InWorldUIQuadGeo.get()) {  // others in the quad's local frame
			auto local = [&](const RE::NiPoint3& p) { return q->world.rotate.Transpose() * ((p - q->world.translate) * (1.0f / q->world.scale)); };
			for (auto [nm, n] : { std::pair{ "hmd", vr->UprightHmdNode.get() }, std::pair{ "rightWand", vr->RightWandNode.get() } }) {
				if (n) {
					const auto l = local(n->world.translate);
					logger::info("quad: {} in quad-local = ({:.1f},{:.1f},{:.1f})", nm, l.x, l.y, l.z);
				}
			}
		}
		if (auto* ui = RE::UI::GetSingleton()) {
			for (auto& [name, entry] : ui->menuMap) {
				if (entry.menu && ui->IsMenuOpen(name) && entry.menu->uiMovie) {
					RE::GViewport vp;
					entry.menu->uiMovie->GetViewport(&vp);
					const auto r = entry.menu->uiMovie->GetVisibleFrameRect();
					logger::info("quad: menu '{}' flags={:08X} viewport buf={}x{} at ({},{}) {}x{} | frame ({:.0f},{:.0f})-({:.0f},{:.0f})",
						name.c_str(), entry.menu->menuFlags.underlying(), vp.bufferWidth, vp.bufferHeight, vp.left, vp.top, vp.width,
						vp.height, r.left, r.top, r.right, r.bottom);
				}
			}
		}
		return true;
	}
	// "!tune [name value]": set a live tunable (see Tune.h); bare "!tune" lists them.
	if (a_cmd.rfind("!tune", 0) == 0) {
		std::istringstream in(a_cmd.substr(5));
		std::string        name;
		float              value = 0.0f;
		if (in >> name >> value) {
			shieldkin::tune::Set(name, value);
		}
		logger::info("console: tune {}", shieldkin::tune::List());
		return true;
	}
	// "!bones [name]": dump the remote body's skeleton under a bone (default: right clavicle).
	if (a_cmd.rfind("!bones", 0) == 0) {
		auto* body = shieldkin::avatars::AnyBody();
		auto* root = body ? body->Get3D() : nullptr;
		const std::string start = a_cmd.size() > 7 ? a_cmd.substr(7) : "NPC R Clavicle [RClv]";
		auto* node = root ? root->GetObjectByName(start) : nullptr;
		if (!node) {
			logger::warn("console: !bones: '{}' not found", start);
			return true;
		}
		logger::info("console: bones under '{}' (parent '{}')", start, node->parent ? node->parent->name.c_str() : "-");
		std::function<void(RE::NiAVObject*, int)> dump = [&](RE::NiAVObject* n, int depth) {
			logger::info("console: {}{} local.t=({:.1f},{:.1f},{:.1f}) scale={:.2f}", std::string(depth * 2, ' '), n->name.c_str(),
				n->local.translate.x, n->local.translate.y, n->local.translate.z, n->local.scale);
			if (auto* nn = n->AsNode()) {
				for (auto& c : nn->GetChildren()) {
					if (c) {
						dump(c.get(), depth + 1);
					}
				}
			}
		};
		dump(node, 0);
		return true;
	}
	// "!face [formid]": turn the player toward a remote body (default) or an actor by hex form id.
	// "!near <formid> <units>": stand that far from the actor (south of it), facing it.
	if (a_cmd.rfind("!face", 0) == 0 || a_cmd.rfind("!near ", 0) == 0) {
		std::istringstream in(a_cmd);
		std::string        verb, id;
		float              dist = 0.0f;
		in >> verb >> id >> dist;
		RE::TESObjectREFR* target = id.empty() ? shieldkin::avatars::AnyBody() :
		                                         RE::TESForm::LookupByID<RE::TESObjectREFR>(static_cast<RE::FormID>(std::stoul(id, nullptr, 16)));
		auto* player = RE::PlayerCharacter::GetSingleton();
		if (!target || !player) {
			logger::warn("console: {}: no target", verb);
			return true;
		}
		if (verb == "!near") {
			const auto t = target->GetPosition();
			player->SetPosition(RE::NiPoint3{ t.x, t.y - dist, t.z }, true);
		}
		const auto d = target->GetPosition() - player->GetPosition();
		player->SetAngle(RE::NiPoint3{ 0.0f, 0.0f, std::atan2(d.x, d.y) });
		logger::info("console: {} {:08X} at {:.0f} units", verb, target->GetFormID(), d.Length());
		return true;
	}
	if (a_cmd.rfind("!close ", 0) == 0) {
		const std::string menu = a_cmd.substr(7);
		if (auto* q = RE::UIMessageQueue::GetSingleton()) {
			q->AddMessage(menu, RE::UI_MESSAGE_TYPE::kHide, nullptr);
			logger::info("console: hid menu '{}'", menu);
		}
		return true;
	}
	return false;
}

// Console commands run on the main thread, in order (ConsoleQueue.h says why: a coc run by an SKSE task on a BSJobs
// worker crashed in d3d11). Every RunConsole queues; the frame hook drains it on the main thread. Only when no frame has
// run for 10 s (the main menu, a paused game) does an SKSE task drain it where SKSE runs it, and never a load command
// outside the main menu. (A task never re-adds itself: SKSE runs its queue until empty, so that would spin.)
namespace consolecmd
{
	shieldkin::consolequeue::Queue g_queue;
	std::atomic<DWORD>             g_mainTid{ 0 };         // the process's first thread (CRT -> WinMain -> Main::Update): the game's main thread
	std::atomic<bool>              g_armed{ false };       // a drain task is queued with SKSE
	std::once_flag                 g_pumpOnce;
	std::atomic<std::int64_t>      g_lastMainPassMs{ 0 };  // when a drain last ran on the main thread (steady clock ms)
	std::atomic<std::uint64_t>     g_passes{ 0 }, g_starvedRuns{ 0 };
	constexpr std::int64_t         kStarvedMs = 10000;     // no main-thread pass in this long: run where the task is (the old path), logged

	std::int64_t NowMs()
	{
		return std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now().time_since_epoch()).count();
	}

	// The process's primary thread: the one created first. The watchdog's hang reports show the game thread rooted at the
	// CRT entry and WinMain, so this is it, whichever thread SKSE loads plugins on.
	DWORD PrimaryThread()
	{
		DWORD      best = 0;
		FILETIME   bestT{ 0xFFFFFFFF, 0x7FFFFFFF };
		const auto snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
		if (snap == INVALID_HANDLE_VALUE) {
			return 0;
		}
		THREADENTRY32 te{};
		te.dwSize = sizeof te;
		for (BOOL ok = Thread32First(snap, &te); ok; ok = Thread32Next(snap, &te)) {
			if (te.th32OwnerProcessID != GetCurrentProcessId()) {
				continue;
			}
			if (const auto h = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, FALSE, te.th32ThreadID)) {
				FILETIME c{}, x{}, k{}, u{};
				if (GetThreadTimes(h, &c, &x, &k, &u) && CompareFileTime(&c, &bestT) < 0) {
					bestT = c;
					best = te.th32ThreadID;
				}
				CloseHandle(h);
			}
		}
		CloseHandle(snap);
		return best;
	}

	bool LoadingScreenUp()
	{
		auto* ui = RE::UI::GetSingleton();
		return ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME);
	}

	void Arm();

	void RunOne(const std::string& a_cmd)
	{
		if (!RunNativeNow(a_cmd)) {
			RunConsoleNow(a_cmd);
		}
	}

	// ---- the main thread's job queue (MainThread.h): one pump with the console's ----
	shieldkin::mainqueue::Queue g_jobs;
	std::atomic<bool>           g_jobsArmed{ false };
	std::atomic<std::uint64_t>  g_jobFallbacks{ 0 };
	constexpr std::int64_t      kReadStallMs = 150;  // no frame this long: a read job may run where a UI task lands
	double                      g_frameJobsMaxUs = 0.0, g_frameJobsTotalUs = 0.0;  // (main thread) this window's frames
	std::uint64_t               g_frameJobsFrames = 0;
	std::int64_t                g_jobsReportAt = 0;

	void ReportJobs(std::int64_t a_now)
	{
		if (a_now < g_jobsReportAt) {
			return;
		}
		const bool first = g_jobsReportAt == 0;
		g_jobsReportAt = a_now + 30000;
		if (first) {
			return;
		}
		auto stats = g_jobs.TakeStats(true);
		std::string sites;
		for (const auto& [site, st] : stats) {
			sites += std::format(" {}: {} ran ({} on main, {} replaced), mean {:.0f} us, max {:.0f} us;", site, st.ran, st.ranOnMain, st.replaced,
				st.ran ? st.totalUs / st.ran : 0.0, st.maxUs);
		}
		logger::info("mainthread: jobs per frame {:.1f} us mean, {:.0f} us max over {} frames; {} fallback passes;{}",
			g_frameJobsFrames ? g_frameJobsTotalUs / g_frameJobsFrames : 0.0, g_frameJobsMaxUs, g_frameJobsFrames, g_jobFallbacks.load(), sites);
		g_frameJobsMaxUs = g_frameJobsTotalUs = 0.0;
		g_frameJobsFrames = 0;
	}

	void DrainJobsOnMain(std::int64_t a_now)
	{
		const auto t0 = std::chrono::steady_clock::now();
		if (!g_jobs.Empty()) {
			g_jobs.Drain(true);
		}
		const double us = std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - t0).count();
		g_frameJobsTotalUs += us;
		g_frameJobsMaxUs = (std::max)(g_frameJobsMaxUs, us);
		++g_frameJobsFrames;
		ReportJobs(a_now);
	}

	// No frame lately (a menu pausing the game, the main menu): a UI task runs the jobs. On the main thread everything
	// runs; elsewhere reads after 150 ms and world changes only after 10 s (MainQueue.h), logged.
	//
	// Never off the main thread while the game is loading (a save: kPreLoadGame to kPostLoadGame; any loading screen): the
	// game thread is then tearing down and rebuilding the very forms a "read" walks, so a read is a use-after-free. Gym
	// 1117-0435, -1156 and -1224 (five games): ShieldKin.dll crashed in eyes.Compose's coop::StateJson -> GetGoldAmount
	// (the player's inventory) on the UI-task thread 628, 1 s into the fresh start's `load ck_gym`. The jobs wait for the
	// first frame after the load (the eyes file goes stale meanwhile, which fresh.py allows under a loading screen).
	std::atomic<bool> g_saveLoading{ false }, g_loadingMenu{ false };
	std::atomic<int>  g_fallbackBusy{ 0 };  // off-main fallback passes running now
	std::atomic<std::uint64_t> g_fallbackHeld{ 0 };

	void DrainJobsFallback()
	{
		g_jobsArmed = false;
		const auto stall = NowMs() - g_lastMainPassMs.load();
		if (stall <= kReadStallMs || g_jobs.Empty()) {
			return;
		}
		const DWORD tid = GetCurrentThreadId();
		const bool  onMain = tid == g_mainTid.load();
		struct Busy
		{
			Busy() { ++g_fallbackBusy; }
			~Busy() { --g_fallbackBusy; }
		} busy;  // (before the check: OnSaveLoad sets the flag, then waits for this to drop; seq_cst both sides)
		if (!onMain && (g_saveLoading.load() || g_loadingMenu.load())) {
			if (const auto h = ++g_fallbackHeld; h <= 5 || h % 1000 == 0) {
				logger::info("mainthread: no frame in {} ms, the game loading: {} job(s) wait for the main thread ({} such passes)", stall, g_jobs.Size(), h);
			}
			return;
		}
		const auto  n = ++g_jobFallbacks;
		if (n <= 5 || n % 1000 == 0) {
			logger::info("mainthread: no frame in {} ms: {} job(s) from a UI task on thread {} ({}) ({} such passes)", stall, g_jobs.Size(), tid,
				onMain ? "the main thread: all run" : "not the main thread: reads only, world changes wait", n);
		}
		g_jobs.Drain(onMain, true, stall > kStarvedMs);
	}

	// kPreLoadGame (on the game thread, before the load touches a form): no off-main pass may start, and one already
	// running is waited out (bounded: a pass is a few ms, at worst a few hundred). kPostLoadGame / kNewGame: free again.
	void OnSaveLoad(bool a_starting)
	{
		g_saveLoading = a_starting;
		if (!a_starting) {
			return;
		}
		const auto t0 = NowMs();
		while (g_fallbackBusy.load() > 0 && NowMs() - t0 < 2000) {
			std::this_thread::sleep_for(std::chrono::milliseconds(1));
		}
		if (const auto waited = NowMs() - t0; waited > 0) {
			logger::info("mainthread: the load waited {} ms for an off-main job pass to end{}", waited, g_fallbackBusy.load() > 0 ? " (gave up: still running)" : "");
		}
	}

	void OnLoadingMenu(bool a_open) { g_loadingMenu = a_open; }

	void ArmJobs()
	{
		if (g_jobs.Empty() || NowMs() - g_lastMainPassMs.load() <= kReadStallMs || g_jobsArmed.exchange(true)) {
			return;
		}
		if (auto* tasks = SKSE::GetTaskInterface()) {
			tasks->AddUITask([] { DrainJobsFallback(); });
		} else {
			g_jobsArmed = false;
		}
	}

	// The main thread's pass: the frame hook's end (PlayerCharacter::Update on the WinMain thread, after the player's own
	// update and ours): the jobs first, then the console. Gym batch-1108-0042 logged every SKSE task pass on a BSJobs worker (threads 436-460), in the main
	// menu and in the world, never on the main thread: the frame is the main thread's only regular stop of ours.
	std::atomic<std::int64_t> g_lastFrameMs{ 0 };  // when the frame hook last ran its pass (the menu pass stands aside while it does)

	// A command that waited over a second (a paused game held it): logged with the menu that was up, the before/after measure of the menu pass.
	void NoteWait(const char* a_where)
	{
		const auto s = g_queue.GetStats();
		if (s.lastPassMaxWaitMs > 1000) {
			static std::uint64_t n = 0;
			if (++n <= 50 || n % 100 == 0) {
				logger::info("console: a command waited {} ms ({}; longest so far {} ms)", s.lastPassMaxWaitMs, a_where, s.maxWaitMs);
			}
		}
	}

	void DrainOnMain()
	{
		const auto now = NowMs();
		g_lastMainPassMs = now;
		g_lastFrameMs = now;
		g_saveLoading = false;  // (a frame ran: the load is over; a missed message or menu event must not hold the jobs for ever)
		g_loadingMenu = LoadingScreenUp();
		DrainJobsOnMain(now);
		if (g_queue.Empty()) {
			return;
		}
		const auto pass = ++g_passes;
		if (pass <= 5 || pass % 500 == 0) {
			logger::info("console: main-thread pass {} on thread {}: {} queued", pass, GetCurrentThreadId(), g_queue.Size());
		}
		if (g_queue.Drain(true, LoadingScreenUp, RunOne)) {
			NoteWait("the frame");
		}
		const auto s = g_queue.GetStats();
		if (!g_queue.Empty() && s.heldLoading > 0 && (s.heldLoading <= 5 || s.heldLoading % 100 == 0)) {
			logger::info("console: {} command(s) wait: a load command waits for the loading screen to close ({} such passes)", g_queue.Size(), s.heldLoading);
		}
	}

	// The menu pass (MainThread.h MenuPass): a menu pauses the game, so no frame runs; its AdvanceMovie, on the main thread, runs our queues.
	// Safe on the main thread (MainQueue.h: there everything may run): the world is paused, as it is when the real console runs a command
	// from its own (pausing) menu, and we run after the menu's own advance, between its frames. Load commands wait for a real frame (the
	// 10 s DrainTask rule still covers them), and nothing runs while a save loads or a loading screen is up (5b02d85b) or in the main menu.
	std::int64_t  g_lastMenuPassMs = 0;  // (main thread only)
	std::uint64_t g_menuPasses = 0, g_menuPassJobs = 0, g_menuPassCmds = 0;

	void MenuPass()
	{
		if (GetCurrentThreadId() != g_mainTid.load()) {
			return;
		}
		const auto now = NowMs();
		const auto lastFrame = g_lastFrameMs.load();
		if (lastFrame == 0 || !shieldkin::menupause::MenuPassDue(now, lastFrame, g_lastMenuPassMs)) {
			return;  // (never in a game yet, or the frame hook runs: an unpaused menu)
		}
		auto* ui = RE::UI::GetSingleton();
		if (!ui || g_saveLoading.load() || g_loadingMenu.load() || ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME) || ui->IsMenuOpen(RE::MainMenu::MENU_NAME)) {
			return;
		}
		g_lastMenuPassMs = now;
		g_lastMainPassMs = now;  // (a main-thread pass: the off-main stall fallbacks stand aside)
		shieldkin::watchdog::Beat();  // (the main thread is alive: the watchdog's 120 s allowance for a paused game is now only a backstop)
		shieldkin::watchdog::Where("menu pass (a paused game)");
		const auto pass = ++g_menuPasses;
		shieldkin::arbitration::KeepAlive();
		shieldkin::menus::Refresh();  // (a closed menu's flags for its next show: the vote's box while the game is paused)
		if (shieldkin::gates::Get().menuPassFacts) {
			shieldkin::statepipe::Update(true);  // (r1126: before the queues, which then run what it asks for in this same pass)
		}
		std::size_t jobs = 0, cmds = 0;
		if (!g_jobs.Empty()) {
			jobs = g_jobs.Drain(true);
		}
		if (!g_queue.Empty()) {
			cmds = g_queue.Drain(true, [] { return true; }, RunOne);  // (a load command waits for a frame: see above)
		}
		g_menuPassJobs += jobs;
		g_menuPassCmds += cmds;
		if (pass <= 3 || cmds > 0 || pass % 2000 == 0) {
			const auto s = g_queue.GetStats();
			logger::info("mainthread: menu pass {} (no frame for {} ms; {} pausing menu(s)): {} job(s), {} command(s){}; {} jobs, {} commands under paused menus so far",
				pass, now - lastFrame, ui->numPausesGame, jobs, cmds, cmds ? std::format(", the oldest waited {} ms", s.lastPassMaxWaitMs) : std::string(),
				g_menuPassJobs, g_menuPassCmds);
		}
		if (cmds) {
			NoteWait("a menu pass");
		}
		shieldkin::watchdog::Where("engine: after the menu pass");
	}

	// No frame for 10 s with commands waiting (the main menu, a paused game, a stuck menu to close): an SKSE task runs them
	// where SKSE runs it (a worker, as every command ran before this queue). A load command waits for the main thread
	// unless the main menu is up (no world, no frame to wait for): a cell load on a worker is the d3d11 crash.
	void DrainTask()
	{
		g_armed = false;
		const auto now = NowMs();
		if (now - g_lastMainPassMs.load() <= kStarvedMs || g_queue.Empty()) {
			return;
		}
		auto*      ui = RE::UI::GetSingleton();
		const bool mainMenu = ui && ui->IsMenuOpen(RE::MainMenu::MENU_NAME);
		const auto n = ++g_starvedRuns;
		if (n <= 5 || n % 100 == 0) {
			logger::info("console: no frame in {} s: {} command(s) run on thread {} (main {}){} ({} such passes)", (now - g_lastMainPassMs.load()) / 1000, g_queue.Size(),
				GetCurrentThreadId(), g_mainTid.load(), mainMenu ? ", the main menu" : "; a load command waits for a frame", n);
		}
		if (g_queue.Drain(true, [mainMenu] { return !mainMenu || LoadingScreenUp(); }, RunOne)) {
			NoteWait("no frame for 10 s: an SKSE task");
		}
	}

	void Arm()
	{
		if (g_queue.Empty() || NowMs() - g_lastMainPassMs.load() <= kStarvedMs || g_armed.exchange(true)) {
			return;
		}
		if (auto* tasks = SKSE::GetTaskInterface()) {
			tasks->AddTask([] { DrainTask(); });
		} else {
			g_armed = false;
			logger::error("console: no SKSE task interface; {} command(s) wait", g_queue.Size());
		}
	}

	void StartPump()
	{
		std::call_once(g_pumpOnce, [] {
			std::thread([] {
				for (;;) {
					std::this_thread::sleep_for(std::chrono::milliseconds(20));
					Arm();
					ArmJobs();
				}
			}).detach();
		});
	}
}

namespace shieldkin::mainthread
{
	namespace
	{
		std::mutex            g_probeLock;
		std::set<std::string> g_probed;
	}

	bool OnMain() { return GetCurrentThreadId() == consolecmd::g_mainTid.load(); }

	void MenuPass() { consolecmd::MenuPass(); }

	void Probe(const char* a_site)
	{
		{
			std::scoped_lock l(g_probeLock);
			if (!g_probed.insert(a_site).second) {
				return;
			}
		}
		const DWORD tid = GetCurrentThreadId();
		logger::info("thread: {} runs on thread {} ({}; main {})", a_site, tid, tid == consolecmd::g_mainTid.load() ? "the main thread" : "NOT the main thread",
			consolecmd::g_mainTid.load());
	}

	namespace
	{
		void PostImpl(const char* a_site, Kind a_kind, std::function<void()> a_fn, bool a_latest)
		{
			consolecmd::g_jobs.Push(a_site, a_kind, [a_site, fn = std::move(a_fn)] {
				Probe(a_site);
				fn();
			}, a_latest);
			consolecmd::StartPump();
		}
	}

	void Post(const char* a_site, Kind a_kind, std::function<void()> a_fn) { PostImpl(a_site, a_kind, std::move(a_fn), false); }
	void PostLatest(const char* a_site, Kind a_kind, std::function<void()> a_fn) { PostImpl(a_site, a_kind, std::move(a_fn), true); }
}

void RunConsole(const std::string& a_cmd)
{
	consolecmd::g_queue.Push(a_cmd);
	consolecmd::StartPump();
	consolecmd::Arm();
}

DWORD WINAPI ConsoleBridgeThread(LPVOID)
{
	const char*       name = std::getenv("SHIELDKIN_NAME");
	const std::string path = name && *name ? std::format("Data/SKSE/Plugins/ShieldKin-cmd-{}.txt", name) : "Data/SKSE/Plugins/ShieldKin-cmd.txt";
	for (;;) {
		// (a bot whose attack driver is on is polled five times as often: a brain's intents are about 0.1 s old when they run)
		Sleep(shieldkin::attack::Active() ? 100 : 500);
		try {
			std::ifstream in(path);
			if (!in) {
				continue;
			}
			std::vector<std::string> lines;
			for (std::string line; std::getline(in, line);) {
				if (!line.empty() && line.back() == '\r') {
					line.pop_back();
				}
				if (!line.empty()) {
					lines.push_back(line);
				}
			}
			in.close();
			if (!lines.empty()) {
				std::ofstream(path, std::ios::trunc).close();
				for (const auto& l : lines) {
					RunConsole(l);
				}
			}
		} catch (...) {
		}
	}
}

void StartConsoleBridge()
{
	if (GetPrivateProfileIntA("Dev", "RemoteConsole", 0, "Data/SKSE/Plugins/ShieldKin.ini") == 0) {
		return;
	}
	if (const auto h = CreateThread(nullptr, 0, ConsoleBridgeThread, nullptr, 0, nullptr)) {
		CloseHandle(h);
		g_testBridge.store(true);
		logger::warn("console: the TEST bridge is on ([Dev] RemoteConsole=1): commands in ShieldKin-cmd.txt run in this game. Not for play.");
	}
}

void RunConsole(const std::string& a_cmd);

// Test harness: [Test] AutoCOC=<cell> in ShieldKin.ini runs "coc <cell>" from the main menu once,
// then dresses the default (naked) character in farm clothes and boots.
void MaybeAutoCOC()
{
	static bool done = false;
	char        cell[128]{};
	GetPrivateProfileStringA("Test", "AutoCOC", "", cell, sizeof cell, "Data/SKSE/Plugins/ShieldKin.ini");
	// Extra test players (extra-instance.sh): SHIELDKIN_COC wins over the ini (and over AutoNewGame).
	if (const char* env = std::getenv("SHIELDKIN_COC"); env && *env) {
		std::snprintf(cell, sizeof cell, "%s", env);
	}
	if (done || !cell[0]) {
		return;
	}
	done = true;
	const std::string cmd = std::string("coc ") + cell;
	std::thread([cmd] {
		std::this_thread::sleep_for(std::chrono::seconds(3));
		logger::info("test: auto-running '{}'", cmd);
		RunConsole(cmd);
		std::this_thread::sleep_for(std::chrono::seconds(6));  // after the cell has loaded
		for (const char* c : { "player.additem 1BE1A 1", "player.additem 1BE1B 1", "player.equipitem 1BE1A", "player.equipitem 1BE1B" }) {
			RunConsole(c);
		}
		// Extra test players: their character (SHIELDKIN_RACE), then to where the party is (SHIELDKIN_JOIN_AT,
		// e.g. the opening cart); the server's commands seat and move them from there.
		if (const char* race = std::getenv("SHIELDKIN_RACE"); race && *race) {
			RunConsole(std::string("player.setrace ") + race);
			std::this_thread::sleep_for(std::chrono::seconds(2));
		}
		if (const char* at = std::getenv("SHIELDKIN_JOIN_AT"); at && *at) {
			RunConsole(std::string("player.moveto ") + at);
		}
	}).detach();
}

// New Game hands the quests to the server before the game sets its first stages (MQ101 is at stage 10
// within ~50 ms of the press, before any menu event): the main menu's StartNewGame handler is wrapped.
namespace newgame
{
	RE::FxDelegateHandler::CallbackFn* g_original = nullptr;
	bool                               g_chargenFirst = false;  // open character creation once the world is up
	bool                               g_chargenDone = false;   // made in this session: the story's own race menu closes at once
	std::atomic<bool>                  g_pressed{ false };      // New Game pressed (by a player or the test harness)
	std::atomic<bool>                  g_loading{ false };      // ... and the new game began loading (a loading screen right after)
	std::chrono::steady_clock::time_point g_pressedAt, g_menuOpenedAt;

	void Thunk(const RE::FxDelegateArgs& a_args)
	{
		shieldkin::quests::OnGameStarted();
		g_chargenFirst = shieldkin::net::MyId() != 0;  // in a Shield-Kin session: characters are made before the story
		g_pressed = true;
		g_pressedAt = std::chrono::steady_clock::now();
		if (g_original) {
			g_original(a_args);
		}
	}

	void Wrap()
	{
		SKSE::GetTaskInterface()->AddUITask([] {
			shieldkin::mainthread::Probe("newgame.Wrap (UI task)");
			auto* ui = RE::UI::GetSingleton();
			auto  menu = ui ? ui->GetMenu(RE::MainMenu::MENU_NAME) : RE::GPtr<RE::IMenu>{};
			auto* defn = menu && menu->fxDelegate ? menu->fxDelegate->callbacks.GetAlt("StartNewGame") : nullptr;
			if (defn && defn->callback && defn->callback != Thunk) {
				g_original = defn->callback;
				defn->callback = Thunk;
			}
		});
	}
}

// Index controllers (any headset whose sticks the game hears as a Vive wand's, e.g. under xrizer): VR's control
// map moves you with the stick only on Oculus and Windows MR controllers, and a Vive wand's pad. The game hears
// the Index left stick as the Vive secondary's id 0x0B and the right as the primary's 0x0C: give them Move and
// Look, as the gamepad has them, where nothing else is mapped there.
void BindIndexSticks()
{
	auto* cm = RE::ControlMap::GetSingleton();
	auto* ctx = cm ? cm->controlMap[RE::UserEvents::INPUT_CONTEXT_ID::kGameplay] : nullptr;
	if (!ctx || !REL::Module::IsVR()) {
		return;
	}
	struct Bind
	{
		const char*       event;
		RE::INPUT_DEVICE  device;
		std::uint16_t     key;
	};
	// Activate (doors, people, things) is A on the right hand, as on the Oculus right controller: a Vive wand had none.
	for (const auto& b : { Bind{ "Move", RE::INPUT_DEVICE::kViveSecondary, 0x0B }, Bind{ "Look", RE::INPUT_DEVICE::kVivePrimary, 0x0C },
			 Bind{ "Activate", RE::INPUT_DEVICE::kVivePrimary, 0x07 } }) {
		auto& mine = ctx->deviceMappings[static_cast<std::size_t>(b.device)];
		const auto taken = std::ranges::any_of(mine, [&](const auto& m) { return m.eventID == b.event || m.inputKey == b.key; });
		if (taken) {
			continue;
		}
		for (const auto& m : ctx->deviceMappings[static_cast<std::size_t>(RE::INPUT_DEVICE::kGamepad)]) {
			if (m.eventID == b.event) {
				auto copy = m;
				copy.inputKey = b.key;
				mine.push_back(copy);
				std::ranges::stable_sort(mine, {}, &RE::ControlMap::UserEventMapping::inputKey);  // looked up by binary search
				logger::info("input: {} on the {} hand's {:#x} (Index controllers)", b.event, b.device == RE::INPUT_DEVICE::kViveSecondary ? "left" : "right", b.key);
				break;
			}
		}
	}
}

// The VR device sends a Vive wand's stick events unnamed (its pad works differently): name them from the control map
// (above) before the game's own handlers hear them, so it walks and turns. First in line of the input listeners.
class StickNamer : public RE::BSTEventSink<RE::InputEvent*>
{
public:
	static StickNamer* Get()
	{
		static StickNamer instance;
		return &instance;
	}

	RE::BSEventNotifyControl ProcessEvent(RE::InputEvent* const* a_event, RE::BSTEventSource<RE::InputEvent*>*) override
	{
		for (auto* e = a_event ? *a_event : nullptr; e; e = e->next) {
			auto* t = e->AsThumbstickEvent();
			if (t) {
				shieldkin::loadouts::OnStick(t);  // (the wheel reads the stick here, ahead of the game's handlers, and zeroes it while open)
				// Which controller family the game took these hands for (no real headset's is on record: every log so far is a bot's Vive-class device 3): once per family.
				static std::array<std::atomic<bool>, static_cast<std::size_t>(RE::INPUT_DEVICE::kVRTotal)> seen{};
				const auto dev = static_cast<std::size_t>(t->GetDevice());
				if (dev < seen.size() && !seen[dev].exchange(true)) {
					logger::info("input: sticks arrive from device {} (3/4 Vive class, 5/6 Oculus, 7/8 Windows MR)", dev);
				}
			}
			if (!t || (t->GetDevice() != RE::INPUT_DEVICE::kVivePrimary && t->GetDevice() != RE::INPUT_DEVICE::kViveSecondary)) {
				continue;
			}
			// The Lockpicking Menu hears only RotatePick and RotateLock (SkyrimVR.exe 1.4.15 FUN_1408C41C0, docs/re/INTERACTION.md section 12); a wand's stick says
			// 'Look' or nothing and the pick never moved (every lockpick-novice run on record: the menu opened, "moved the pick +0.0" on every axis).
			// (a Vive-class device only: an Oculus device reaches here never. Its rows in ControlMapVR.txt name the left stick RotatePick and the right RotateLock, so the game hears it unaided.)
			if (auto* ui = RE::UI::GetSingleton(); ui && ui->IsMenuOpen(RE::LockpickingMenu::MENU_NAME)) {
				t->userEvent = "RotatePick";
				continue;
			}
			static const RE::BSFixedString kRotatePick{ "RotatePick" };
			if (!t->userEvent.empty() && t->userEvent != kRotatePick) {
				continue;
			}
			if (const auto name = RE::ControlMap::GetSingleton()->GetUserEventName(t->GetIDCode(), t->GetDevice()); !name.empty()) {
				t->userEvent = name;
			}
		}
		return RE::BSEventNotifyControl::kContinue;
	}
};

// Naming the character (M1: characters made in the lobby). VR asks for the name with the headset runtime's own
// keyboard, which ours don't have (WiVRn, Monado): the game waits on it for ever. In a session the player already
// gave their name when joining, so "Finish and name your character?" -> Ok names the character that: the call the
// menu's own Accept makes (GameDelegate ChangeName). buttonPress (the message box's) says which answer it was.
namespace naming
{
	RE::FxDelegateHandler::CallbackFn* g_original = nullptr;
	std::atomic<int>                   g_answer{ -1 };  // the last message box answer over character creation

	void Thunk(const RE::FxDelegateArgs& a_args)
	{
		g_answer = a_args.GetArgCount() > 0 && a_args[0].IsNumber() ? static_cast<int>(a_args[0].GetNumber()) : -1;
		if (g_original) {
			g_original(a_args);
		}
	}

	void OnMessageBox(bool a_opening)
	{
		if (!REL::Module::IsVR() || shieldkin::net::MyId() == 0 || !RE::UI::GetSingleton()->IsMenuOpen(RE::RaceSexMenu::MENU_NAME)) {
			return;
		}
		if (a_opening) {
			g_answer = -1;
			SKSE::GetTaskInterface()->AddUITask([] {
				shieldkin::mainthread::Probe("naming.HookBox (UI task)");
				auto  box = RE::UI::GetSingleton()->GetMenu(RE::MessageBoxMenu::MENU_NAME);
				auto* defn = box && box->fxDelegate ? box->fxDelegate->callbacks.GetAlt("buttonPress") : nullptr;
				if (defn && defn->callback && defn->callback != Thunk) {
					g_original = defn->callback;
					defn->callback = Thunk;
				}
			});
			return;
		}
		if (g_answer != 0) {
			return;  // Cancel: still making the character
		}
		std::thread([] {
			std::this_thread::sleep_for(std::chrono::milliseconds(1500));
			SKSE::GetTaskInterface()->AddUITask([] {
				shieldkin::mainthread::Probe("naming.ChangeName (UI task)");
				auto* ui = RE::UI::GetSingleton();
				auto  menu = ui->GetMenu(RE::RaceSexMenu::MENU_NAME);
				if (!menu || !menu->uiMovie || ui->IsMenuOpen(RE::MessageBoxMenu::MENU_NAME)) {
					return;
				}
				const std::string name = shieldkin::net::MyName();
				RE::GFxValue      params, n, args[2];
				menu->uiMovie->CreateArray(&params);
				menu->uiMovie->CreateString(&n, name.c_str());
				params.PushBack(n);
				args[0] = "ChangeName";
				args[1] = params;
				const bool ok = menu->uiMovie->Invoke("_global.gfx.io.GameDelegate.call", nullptr, args, 2);
				logger::info("chargen: named the character '{}' (the lobby name){}", name, ok ? "" : ": the call failed");
			});
		}).detach();
	}
}

// Press New Game until a game has really started (the main menu's own StartNewGame, through the pointer as a person clicks NEW;
// the menu can be mid-close/reopen; the press then finds no menu): every 3 s, for up to 3 minutes. On the caller's thread (it sleeps).
// The test harness's AutoNewGame and the dev bridge's `!newgame` (the gym runner, player-bot.sh: its window keystrokes went to no
// window three times and left Bjorn at the main menu for a whole leg, mq-run round 44) both press here.
void PressNewGameUntilLoading()
{
	// Press New Game until a game has really started (the main menu can be mid-close/reopen when the party
	// completes; the press then finds no menu): every 3 s, for up to 3 minutes.
	for (int attempt = 0; !newgame::g_loading && attempt < 60; ++attempt) {
		SKSE::GetTaskInterface()->AddUITask([] {
			shieldkin::mainthread::Probe("test.ClickNew (UI task)");
			auto* ui = RE::UI::GetSingleton();
			auto  menu = ui ? ui->GetMenu(RE::MainMenu::MENU_NAME) : RE::GPtr<RE::IMenu>{};
			const auto now = std::chrono::steady_clock::now();
			// (a game with saves asks "Start a new game?" after NEW: our own click's question is answered Yes, as a person does)
			static std::chrono::steady_clock::time_point clickedAt{};
			if (!newgame::g_loading && ui && ui->IsMenuOpen(RE::MessageBoxMenu::MENU_NAME) && now - clickedAt < std::chrono::seconds(15)) {
				logger::info("test: the question after NEW: {}", shieldkin::pointer::ClickText("Yes") ? "clicked Yes" : "no Yes to click");
				return;
			}
			if (newgame::g_loading || !menu || !ui->IsMenuOpen(RE::MainMenu::MENU_NAME) || ui->IsMenuOpen(RE::MessageBoxMenu::MENU_NAME) ||
				now - newgame::g_menuOpenedAt < std::chrono::seconds(10) || (newgame::g_pressed && now - newgame::g_pressedAt < std::chrono::seconds(10))) {
				return;  // not ready (a menu still in its intro ignores the press), or a press is still taking effect
			}
			// As a person does: point at NEW and click (the same pointer path as the headset's laser). The press
			// goes through the menu's own StartNewGame (newgame::Thunk).
			if (shieldkin::pointer::ClickText("NEW")) {
				clickedAt = now;
				logger::info("test: clicked NEW");
			}
		});
		std::this_thread::sleep_for(std::chrono::seconds(3));
	}
	// With several games loading at once the main menu can stay up over the running game: close it.
	std::this_thread::sleep_for(std::chrono::seconds(10));
	SKSE::GetTaskInterface()->AddUITask([] {
		shieldkin::mainthread::Probe("test.CloseMainMenu (UI task)");
		if (newgame::g_loading && RE::UI::GetSingleton()->IsMenuOpen(RE::MainMenu::MENU_NAME)) {
			logger::info("test: the main menu is still up over the game; closing it");
			RE::UIMessageQueue::GetSingleton()->AddMessage(RE::MainMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
		}
	});
}

// Test harness: [Test] AutoNewGame=1 in ShieldKin.ini starts a new game from the main menu once (the
// main menu's own "StartNewGame" call, as its New button makes), for quest run-throughs from the cart.
void MaybeAutoNewGame()
{
	static bool done = false;
	const char* coc = std::getenv("SHIELDKIN_COC");
	if (done || (coc && *coc) || GetPrivateProfileIntA("Test", "AutoNewGame", 0, "Data/SKSE/Plugins/ShieldKin.ini") == 0) {
		return;
	}
	done = true;
	std::thread([] {
		std::this_thread::sleep_for(std::chrono::seconds(3));
		// The story starts when the party is here ([Test] PartySize): everyone rides the same carts.
		const auto party = static_cast<std::size_t>(GetPrivateProfileIntA("Test", "PartySize", 1, "Data/SKSE/Plugins/ShieldKin.ini"));
		for (int waited = 0; shieldkin::net::PlayerCount() < party && waited < 600; ++waited) {
			if (waited % 30 == 0) {
				logger::info("test: waiting for the party ({} of {} here)", shieldkin::net::PlayerCount(), party);
			}
			std::this_thread::sleep_for(std::chrono::seconds(1));
		}
		PressNewGameUntilLoading();
	}).detach();
}

// Multiplayer: a tutorial tip ("Health Low", "Stamina Low") pauses the game and takes the controllers until the grip
// closes it. With others in the world that freezes one player mid-fight (2026-10-26: a tip held a test game for 7
// minutes). In a multiplayer game the tip shows as it is but pauses nothing and takes no input: the player plays on,
// and it closes itself after a while.
namespace tips
{
	RE::UI::Create_t* g_create = nullptr;
	double            g_openedAt = 0.0;  // when the open tip appeared (0: none)
	constexpr double  kShowFor = 8.0;    // seconds

	RE::IMenu* Create()
	{
		auto* menu = g_create();
		if (menu && shieldkin::net::Enabled()) {
			using F = RE::UI_MENU_FLAGS;
			menu->menuFlags.reset(F::kPausesGame, F::kModal, F::kUsesMenuContext, F::kUsesCursor, F::kUpdateUsesCursor,
				F::kFreezeFrameBackground, F::kFreezeFramePause);
			menu->inputContext = RE::IMenu::Context::kNone;
		}
		return menu;
	}

	void Install()
	{
		auto* ui = RE::UI::GetSingleton();
		if (!ui) {
			return;
		}
		const auto it = ui->menuMap.find(RE::BSFixedString(RE::TutorialMenu::MENU_NAME));
		if (it == ui->menuMap.end() || !it->second.create) {
			logger::warn("tips: the Tutorial Menu isn't registered; tips will pause the game");
			return;
		}
		g_create = it->second.create;
		it->second.create = Create;
		logger::info("tips: tutorial tips don't pause a multiplayer game");
	}

	void Update()
	{
		if (!g_create || !shieldkin::net::Enabled()) {
			return;
		}
		const double now = std::chrono::duration<double>(std::chrono::steady_clock::now().time_since_epoch()).count();
		if (!RE::UI::GetSingleton()->IsMenuOpen(RE::TutorialMenu::MENU_NAME)) {
			g_openedAt = 0.0;
		} else if (g_openedAt == 0.0) {
			g_openedAt = now;
		} else if (now - g_openedAt > kShowFor) {
			RE::UIMessageQueue::GetSingleton()->AddMessage(RE::TutorialMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
			g_openedAt = now;  // (one hide per kShowFor if it's slow to go)
		}
	}
}

// Diagnostics for in-headset play: every controller button event and menu open/close.
// Dev voice notes: hold either thumbstick in for 1 s to start, again to stop. (Both sticks at once
// is WiVRn's own menu.) The host-side notes daemon (tools/linux/notes-daemon.sh) records the mic
// and transcribes; we only signal and add context.
namespace notes
{
	constexpr std::uint32_t kStickClick = 32;  // OpenVR Axis0 button (thumbstick click)
	constexpr float         kHoldSeconds = 1.0f;
	bool                    g_firedThisHold = false;
	bool                    g_recording = false;
	std::chrono::steady_clock::time_point g_started;

	void Signal(const std::string& a_line)
	{
		std::ofstream("Data/SKSE/Plugins/ShieldKin-notes.log", std::ios::app) << a_line << '\n';
	}

	std::string Context()
	{
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* cell = player ? player->GetParentCell() : nullptr;
		const auto pos = player ? player->GetPosition() : RE::NiPoint3{};
		std::string menus;
		if (auto* ui = RE::UI::GetSingleton()) {
			for (const auto& [name, entry] : ui->menuMap) {
				if (entry.menu && ui->IsMenuOpen(name)) {
					menus += std::string(name.c_str()) + ",";
				}
			}
		}
		return std::format("cell={:08X} '{}' pos=({:.0f},{:.0f},{:.0f}) menus=[{}]", cell ? cell->GetFormID() : 0,
			cell ? cell->GetName() : "", pos.x, pos.y, pos.z, menus);
	}

	void OnButton(const RE::ButtonEvent* a_b)
	{
		if (a_b->GetIDCode() != kStickClick) {
			return;
		}
		if (a_b->IsUp()) {
			g_firedThisHold = false;
			return;
		}
		if (g_firedThisHold || !a_b->IsPressed() || a_b->HeldDuration() < kHoldSeconds) {
			return;
		}
		g_firedThisHold = true;
		const bool expired = g_recording && std::chrono::steady_clock::now() - g_started > std::chrono::seconds(120);
		if (!g_recording || expired) {
			Signal("start " + Context());
			g_recording = true;
			g_started = std::chrono::steady_clock::now();
			RE::SendHUDMessage::ShowHUDMessage("Recording note... hold a thumbstick in to stop");
			logger::info("notes: recording started");
		} else {
			Signal("stop");
			g_recording = false;
			RE::SendHUDMessage::ShowHUDMessage("Note saved");
			logger::info("notes: recording stopped");
		}
	}
}

class InputLogger final :
	public RE::BSTEventSink<RE::InputEvent*>,
	public RE::BSTEventSink<RE::MenuOpenCloseEvent>
{
public:
	static InputLogger* Get()
	{
		static InputLogger instance;
		return &instance;
	}

	RE::BSEventNotifyControl ProcessEvent(RE::InputEvent* const* a_event, RE::BSTEventSource<RE::InputEvent*>*) override
	{
		for (auto* e = a_event ? *a_event : nullptr; e; e = e->next) {
			if (auto* b = e->AsButtonEvent()) {
				shieldkin::pointer::OnButton(b);
				shieldkin::gestures::OnButton(b);
				shieldkin::loadouts::OnButton(b);
				shieldkin::coop::OnButton(b);
				if (b->IsDown()) {
					shieldkin::talk::OnInput();
				}
				if constexpr (kDevBuild) {
					notes::OnButton(b);  // needs held events too
				}
			}
			if (auto* t = e->AsThumbstickEvent()) {  // sticks: what the game hears, about once a second while moved
				static auto last = std::chrono::steady_clock::time_point{};
				if ((t->xValue != 0.0f || t->yValue != 0.0f) && std::chrono::steady_clock::now() - last > std::chrono::seconds(1)) {
					last = std::chrono::steady_clock::now();
					logger::info("input: stick device={} id={} x={:.2f} y={:.2f} event='{}'", static_cast<int>(t->GetDevice()), t->GetIDCode(), t->xValue, t->yValue, t->QUserEvent().c_str());
				}
			}
			// VR's "Press Any Button" (calibration) only hears controller buttons: Enter at the keyboard is a button too.
			if (auto* b = e->AsButtonEvent(); b && b->IsDown() && b->GetDevice() == RE::INPUT_DEVICE::kKeyboard && b->GetIDCode() == 28 &&
				RE::UI::GetSingleton()->IsMenuOpen("CalibrationOptionMenu")) {
				logger::info("input: Enter answers the calibration prompt");
				RE::UIMessageQueue::GetSingleton()->AddMessage("CalibrationOptionMenu", RE::UI_MESSAGE_TYPE::kHide, nullptr);
			}
			if (auto* b = e->AsButtonEvent(); b && (b->IsDown() || b->IsUp())) {
				logger::info("input: device={} id={} {} value={:.2f} held={:.2f}s", static_cast<int>(b->GetDevice()),
					b->GetIDCode(), b->IsDown() ? "down" : "up", b->Value(), b->HeldDuration());
			}
		}
		return RE::BSEventNotifyControl::kContinue;
	}

	RE::BSEventNotifyControl ProcessEvent(const RE::MenuOpenCloseEvent* a_event, RE::BSTEventSource<RE::MenuOpenCloseEvent>*) override
	{
		if (a_event) {
			logger::info("menu: {} {}", a_event->menuName.c_str(), a_event->opening ? "opened" : "closed");
			if (a_event->menuName == RE::LoadingMenu::MENU_NAME) {
				consolecmd::OnLoadingMenu(a_event->opening);  // (no off-main job pass under a loading screen)
				shieldkin::leveledpick::OnLoadingMenu(a_event->opening);  // (r1126)
			}
			shieldkin::avatars::OnMenu(a_event->menuName.c_str(), a_event->opening);
			shieldkin::loadouts::OnMenu(a_event->menuName.c_str(), a_event->opening);
			if (a_event->menuName == RE::LoadingMenu::MENU_NAME || a_event->menuName == RE::MainMenu::MENU_NAME) {
				auto* ui = RE::UI::GetSingleton();
				const auto other = a_event->menuName == RE::LoadingMenu::MENU_NAME ? RE::MainMenu::MENU_NAME : RE::LoadingMenu::MENU_NAME;
				shieldkin::watchdog::SetMenuPause(a_event->opening || (ui && ui->IsMenuOpen(other)));
			}
			if (a_event->opening && a_event->menuName == RE::MapMenu::MENU_NAME) {
				shieldkin::travel::OnMapOpened();
			}
			if (a_event->opening) {
				shieldkin::pointer::OnMenuOpened(a_event->menuName.c_str());
			}
			// A game starts from the menu (New Game or a load) when loading begins with the menu up, before
			// the game sets its first stages (SKSE VR sends no kNewGame); the menu closing confirms it.
			if ((!a_event->opening && a_event->menuName == RE::MainMenu::MENU_NAME) ||
				(a_event->opening && a_event->menuName == RE::LoadingMenu::MENU_NAME && RE::UI::GetSingleton()->IsMenuOpen(RE::MainMenu::MENU_NAME))) {
				shieldkin::quests::OnGameStarted();
			}
			// Characters are made before the story (M1): after New Game, character creation opens as soon as
			// the world is up; the story's own race menu (MQ101 at the block) then closes at once.
			if (!a_event->opening && a_event->menuName == RE::LoadingMenu::MENU_NAME && newgame::g_chargenFirst) {
				newgame::g_chargenFirst = false;
				logger::info("chargen: making the character before the story");
				RunConsole("showracemenu");
				// Test runs: a character for this player (SHIELDKIN_RACE, e.g. ArgonianRace), then on with the story.
				if (GetPrivateProfileIntA("Test", "AutoNewGame", 0, "Data/SKSE/Plugins/ShieldKin.ini") != 0) {
					std::thread([] {
						std::this_thread::sleep_for(std::chrono::seconds(4));
						if (const char* race = std::getenv("SHIELDKIN_RACE"); race && *race) {
							RunConsole(std::string("player.setrace ") + race);
							std::this_thread::sleep_for(std::chrono::seconds(2));
						}
						SKSE::GetTaskInterface()->AddUITask([] {
							shieldkin::mainthread::Probe("test.CloseRaceMenu (UI task)");
							RE::UIMessageQueue::GetSingleton()->AddMessage(RE::RaceSexMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
						});
					}).detach();
				}
			} else if (!a_event->opening && a_event->menuName == RE::LoadingMenu::MENU_NAME && shieldkin::quests::ServerRuns()) {
				shieldkin::appearance::SendMine();  // a loaded game: how this character looks
			}
			if (a_event->menuName == RE::RaceSexMenu::MENU_NAME) {
				if (!a_event->opening) {
					newgame::g_chargenDone = true;
					shieldkin::appearance::SendMine();
				} else if (newgame::g_chargenDone && shieldkin::quests::ServerSaidSo()) {
					logger::info("chargen: the character is already made; closing the story's race menu");
					RE::UIMessageQueue::GetSingleton()->AddMessage(RE::RaceSexMenu::MENU_NAME, RE::UI_MESSAGE_TYPE::kHide, nullptr);
				}
			}
			if (a_event->menuName == RE::MessageBoxMenu::MENU_NAME) {
				naming::OnMessageBox(a_event->opening);
			}
			// Test runs (several games, nobody at the controls): the VR calibration prompt closes itself.
			if (a_event->opening && a_event->menuName == "CalibrationOptionMenu" && GetPrivateProfileIntA("Test", "AutoNewGame", 0, "Data/SKSE/Plugins/ShieldKin.ini") != 0) {
				RE::UIMessageQueue::GetSingleton()->AddMessage("CalibrationOptionMenu", RE::UI_MESSAGE_TYPE::kHide, nullptr);
			}
			// A test player answers "start a new game?" as a person would.
			if (a_event->opening && a_event->menuName == RE::MessageBoxMenu::MENU_NAME && !newgame::g_loading &&
				GetPrivateProfileIntA("Test", "AutoNewGame", 0, "Data/SKSE/Plugins/ShieldKin.ini") != 0 && RE::UI::GetSingleton()->IsMenuOpen(RE::MainMenu::MENU_NAME)) {
				std::thread([] {
					std::this_thread::sleep_for(std::chrono::seconds(1));
					SKSE::GetTaskInterface()->AddUITask([] {
						shieldkin::mainthread::Probe("test.ConfirmNew (UI task)");
						if (shieldkin::pointer::ClickText("Yes") || shieldkin::pointer::ClickText("YES")) {
							logger::info("test: confirmed the new game");
						}
					});
				}).detach();
			}
			if (a_event->opening && a_event->menuName == RE::LoadingMenu::MENU_NAME && newgame::g_pressed &&
				std::chrono::steady_clock::now() - newgame::g_pressedAt < std::chrono::seconds(10)) {
				newgame::g_loading = true;  // the press took: the new game is loading
			}
			if (a_event->opening && a_event->menuName == RE::MainMenu::MENU_NAME) {
				newgame::g_menuOpenedAt = std::chrono::steady_clock::now();
				shieldkin::quests::OnMainMenu();
				shieldkin::net::LeaveIfTurnedOff();
				newgame::Wrap();
				MaybeAutoCOC();  // both: nothing unless [Test] AutoCOC / AutoNewGame (or SHIELDKIN_COC) asks, in any build
				MaybeAutoNewGame();
			}
		}
		return RE::BSEventNotifyControl::kContinue;
	}
};

void OnDataLoaded()
{
	logger::info("OnDataLoaded hook fired");

	const auto* plugin = SKSE::PluginDeclaration::GetSingleton();
	const auto  name = plugin ? plugin->GetName() : "Plugin";

	if (auto* const console = RE::ConsoleLog::GetSingleton()) {
		console->Print("[%s] Loaded successfully!", std::string(name).c_str());
	}
}

bool LoadImpl(const SKSE::LoadInterface* a_skse)
{
	BootTrace("load: enter");
	consolecmd::g_mainTid = consolecmd::PrimaryThread();
	consolecmd::g_lastMainPassMs = consolecmd::NowMs();
	SKSE::Init(a_skse);
	BootTrace("load: SKSE::Init ok");
	SetupLog();
	BootTrace("load: SetupLog ok");
	logger::info("console: main thread {} (the process's first), plugin load on {}", consolecmd::g_mainTid.load(), GetCurrentThreadId());

	const auto* plugin = SKSE::PluginDeclaration::GetSingleton();
	if (!plugin) {
		logger::error("Failed to get plugin declaration");
		return false;
	}
	logger::info("{} v{} loaded", plugin->GetName(), plugin->GetVersion());
	shieldkin::sim::Init();

	const auto* messaging = SKSE::GetMessagingInterface();
	if (!messaging) {
		logger::error("Failed to get SKSE messaging interface");
		return false;
	}

	shieldkin::coop::RegisterSave();
	if (const auto* papyrus = SKSE::GetPapyrusInterface(); !papyrus || !papyrus->Register(shieldkin::statepipe::RegisterPapyrus)) {
		logger::error("traps: the Papyrus registration failed (a trap trigger's own script can still unblock it)");
	}
	if (const auto* papyrus = SKSE::GetPapyrusInterface(); !papyrus || !papyrus->Register(shieldkin::travel::RegisterPapyrus)) {
		logger::error("travel: the Papyrus registration failed (a hired carriage rides one player alone)");
	}
	SetUnhandledExceptionFilter(CrashFilter);
	AddVectoredExceptionHandler(0, CxxThrowReporter);
	std::atexit(OnProcessExit);

	if (!messaging->RegisterListener([](SKSE::MessagingInterface::Message* a_msg) {
			logger::info("SKSE message {}", a_msg->type);
			switch (a_msg->type) {
			case SKSE::MessagingInterface::kPreLoadGame:
				consolecmd::OnSaveLoad(true);
				shieldkin::avatars::OnPreLoad();
				// (round 61, docs/re/crash-load-over-save.md: nothing of ours holds a created reference or a runtime base past the load)
				shieldkin::appearance::OnPreLoad();
				shieldkin::spawns::OnPreLoad();
				shieldkin::corpses::OnPreLoad();  // (r1098)
				shieldkin::unresolved::Forget("a save loads");  // (r1020: a gym scene's fresh start hears each again)
				shieldkin::coop::OnPreLoad();
				shieldkin::harm::OnPreLoad();
				shieldkin::npcs::OnPreLoad();  // (r1036)
				// (a save loading is not the new game: character creation is never opened on it. mq-run round 43, 4131bbc9 batch-1125-1750:
				// Bjorn pressed New Game for leg 0 but the game stayed at the main menu the whole leg; leg 2's `load ck_gym` then closed a
				// loading screen with the New Game's flag still up, 'showracemenu' ran on the loaded save, and the race menu held his game
				// (paused) for the whole leg: MQ103 10 in his game while the server reached 90)
				if (newgame::g_chargenFirst) {
					logger::info("chargen: a save loads, not the new game pressed earlier: no character creation on it");
					newgame::g_chargenFirst = false;
				}
				break;
			case SKSE::MessagingInterface::kSaveGame:
				// (before the engine writes a form: the bodies on their owner's look are saved on the stand-in; Avatars.h OnSave)
				shieldkin::avatars::OnSave();
				shieldkin::npcs::OnSaveGame();  // (r904, AwayNoAi: an NPC we hold with no AI is not saved frozen)
				shieldkin::coop::OnSaveGame();  // (round 448: the party gate's beams are not saved)
				shieldkin::gym::OnSaveGame();   // (round 519: the save that answers a `!gym quicksave`)
				break;
			case SKSE::MessagingInterface::kNewGame:
			case SKSE::MessagingInterface::kPostLoadGame:
				consolecmd::OnSaveLoad(false);
				shieldkin::quests::OnGameStarted();
				shieldkin::errands::OnGameLoaded();
				shieldkin::loadouts::OnGameLoaded();
				shieldkin::grants::OnGameLoaded();
				shieldkin::questcarry::OnGameLoaded();
				shieldkin::clock::OnGameLoaded();
				shieldkin::travel::OnGameLoaded();
				shieldkin::coop::OnGameLoaded();
				shieldkin::npcs::OnGameLoaded();
				shieldkin::statepipe::OnGameLoaded();
				shieldkin::sim::OnGameLoaded();
				break;
			case SKSE::MessagingInterface::kInputLoaded:
				if (auto* input = RE::BSInputDeviceManager::GetSingleton()) {
					input->AddEventSink<RE::InputEvent*>(InputLogger::Get());
					input->PrependEventSink<RE::InputEvent*>(StickNamer::Get());
				}
				break;
			case SKSE::MessagingInterface::kDataLoaded:
				if (auto* ui = RE::UI::GetSingleton()) {
					ui->AddEventSink<RE::MenuOpenCloseEvent>(InputLogger::Get());
				}
				OnDataLoaded();
				tips::Install();
				shieldkin::menus::Install();  // (the pause decision per menu, and the menu pass under a paused one: Menus.h)
				BindIndexSticks();
				StartHeartbeat();
				shieldkin::locomotion::Install();
				shieldkin::hands::Install();
				shieldkin::story::Install();
				shieldkin::grants::Install();
				shieldkin::gifts::Install();
				shieldkin::clock::Install();
				shieldkin::coop::Install();
				shieldkin::deathrelay::Install();
				shieldkin::statepipe::Install();
				shieldkin::npcs::InstallFightGuards();  // (r911: a fighting puppet's target and its fight's end are the server's)
				shieldkin::npcs::InstallMindGuards();  // (r913: a restrained server NPC is not thought for by this game's engine)
				shieldkin::npcs::InstallLookGuards();  // (r921: where a restrained server NPC looks is the server's word)
				shieldkin::grudges::Install();
				shieldkin::loadouts::Install();
				shieldkin::arbitration::Install();
				shieldkin::travel::Install();
				shieldkin::talk::Install();  // (after arbitration: both hook TESNPC::Activate, talk outermost)
				shieldkin::menuhands::Install();
				shieldkin::vote::InstallVignette();
				shieldkin::quests::Install();
				shieldkin::doors::Install();
				shieldkin::brawl::Install();
				shieldkin::knockprobe::Install();
				shieldkin::stealalarm::Install();  // (r890, BlockStealAlarm)
				shieldkin::trespassalarm::Install();  // (r897, BlockTrespassAlarm)
				shieldkin::enginebarks::Install();  // (r898, BlockEngineBarks)
				shieldkin::pickpocket::Install();  // (r894, BlockPickpocketRoll)
				shieldkin::sim::InstallMeleeFilter();
				shieldkin::harm::Install();
				shieldkin::nameguard::Install();
				shieldkin::leveledpick::Install();
				shieldkin::pathguard::Install();
				shieldkin::movediagguard::Install();
				shieldkin::roomattachguard::Install();  // (r1142, RoomAttachQueued)
				shieldkin::lightguard::Install();
				shieldkin::avatars::InstallAssaultGate();
				if constexpr (kDevBuild) {
					shieldkin::combatfx::Install();
				}
				shieldkin::frame::Install([](float a_delta) {
					using shieldkin::watchdog::Where;
					if (static bool checked = false; !checked) {
						// the console's main thread (the process's first) is the frame's: the hang reports show this frame on the WinMain thread
						checked = true;
						const DWORD tid = GetCurrentThreadId();
						if (tid != consolecmd::g_mainTid) {
							logger::warn("console: plugin load was on thread {}, the first frame on {}: the console runs on the frame's", consolecmd::g_mainTid.load(), tid);
							consolecmd::g_mainTid = tid;
						} else {
							logger::info("console: main thread {} (plugin load and the first frame)", tid);
						}
					}
					Where("avatars::Update");
					shieldkin::avatars::Update(shieldkin::net::RemoteReplicas());
					Where("avatars::FollowLeader");
					shieldkin::avatars::FollowLeader();
					Where("corpses::Update");
					shieldkin::corpses::Update();  // (r1098: before the spawns: it asks them for bodies)
					Where("spawns::Update");
					shieldkin::spawns::Update();
					Where("gestures::Update");
					shieldkin::gestures::Update(a_delta);
					Where("story::Update");
					shieldkin::story::Update();
					Where("quests::Update");
					shieldkin::quests::Update();
					Where("vote::Update");
					shieldkin::vote::Update();
					Where("party::Update");
					shieldkin::party::Update();
					Where("doors::Update");
					shieldkin::doors::Update();
					Where("dm::Update");
					shieldkin::dm::Update();
					Where("drive::Update");
					shieldkin::drive::Update();
					Where("loadouts::Update");
					shieldkin::loadouts::Update(a_delta);
					Where("errands::Update");
					shieldkin::errands::Update();
					Where("grants::Update");
					shieldkin::grants::Update();
					Where("gifts::Update");
					shieldkin::gifts::Update();
					Where("questcarry::Update");
					shieldkin::questcarry::Update();
					Where("clock::Update");
					shieldkin::clock::Update();
					Where("travel::Update");
					shieldkin::travel::Update();
					Where("sim::Update");
					shieldkin::sim::Update();
					Where("coop::Update");
					shieldkin::coop::Update();
					Where("grudges::Update");
					shieldkin::grudges::Update();
					Where("arbitration::Update");
					shieldkin::arbitration::Update();
					Where("talk::Update");
					shieldkin::talk::Update();
					Where("loot::Update");
					shieldkin::loot::Update();
					Where("deathrelay::Update");
					shieldkin::deathrelay::Update();
					Where("statepipe::Update");
					shieldkin::statepipe::Update();
					Where("tips::Update");
					tips::Update();
					Where("npcs::Update");
					shieldkin::npcs::Update();
					Where("harm::Update");
					shieldkin::harm::Update();
					Where("senses::Update");
					shieldkin::senses::Update(a_delta);
					Where("brawl::Update");
					shieldkin::brawl::Update(a_delta);
					Where("brawl::bodies::Update");
					shieldkin::brawl::bodies::Update();
					shieldkin::knockprobe::Update();
					if constexpr (kDevBuild) {
						shieldkin::brawl::feel::Update();
						shieldkin::brawl::Watch(a_delta);
					}
					if constexpr (kDevBuild) {
						Where("battle::Update");
						shieldkin::battle::Update(a_delta);
						shieldkin::combatfx::Update(a_delta);
					}
					if (kDevBuild || g_testBridge.load(std::memory_order_relaxed)) {  // the bots' attack driver and fight senses: with the bridge
						Where("attack::Update");
						shieldkin::attack::Update(a_delta);
						shieldkin::fight::Update(a_delta);
					}
					Where("menus::Update");
					shieldkin::menus::Update();
					Where("console::DrainOnMain");
					consolecmd::DrainOnMain();  // last: a coc here loads on the main thread, after everything of ours this frame
				});
				shieldkin::watchdog::Start();
				shieldkin::net::Start();
				shieldkin::eyes::Start();
				shieldkin::senses::Start();
				shieldkin::fight::Start();
				StartConsoleBridge();  // nothing unless [Dev] RemoteConsole=1, in any build
				break;
			default:
				break;
			}
		})) {
		logger::error("Failed to register messaging listener");
		return false;
	}

	return true;
}

SKSEPluginLoad(const SKSE::LoadInterface* a_skse)
{
	PVOID handler = AddVectoredExceptionHandler(1, BootFaultHandler);
	struct Remove { PVOID h; ~Remove() { if (h) RemoveVectoredExceptionHandler(h); } } remove{ handler };
	try {
		const bool ok = LoadImpl(a_skse);
		BootTrace(ok ? "load: ok" : "load: returned false");
		return ok;
	} catch (const std::exception& e) {
		BootTrace(std::string("load: exception: ") + e.what());
	} catch (...) {
		BootTrace("load: unknown exception");
	}
	return false;
}
