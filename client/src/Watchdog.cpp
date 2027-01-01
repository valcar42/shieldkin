#include "Watchdog.h"

#include <tlhelp32.h>
#include <psapi.h>

#include <array>
#include <atomic>
#include <deque>
#include <fstream>
#include <map>
#include <mutex>

namespace shieldkin::watchdog
{
	namespace
	{
		std::atomic<std::int64_t> g_lastBeat{ 0 };  // steady_clock ms
		std::atomic<DWORD>        g_mainTid{ 0 };
		std::atomic<const char*>  g_where{ "none" };
		std::atomic<bool>         g_menuPause{ false };

		std::timed_mutex                   g_stateLock;  // (timed: a game thread hung holding it can't hang us too)
		std::map<std::string, std::string> g_notes;
		std::deque<std::string>            g_story;

		std::filesystem::path g_path;

		std::int64_t NowMs()
		{
			return std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now().time_since_epoch()).count();
		}

		std::string Clock()
		{
			SYSTEMTIME t{};
			GetLocalTime(&t);
			return std::format("{:02}:{:02}:{:02}.{:03}", t.wHour, t.wMinute, t.wSecond, t.wMilliseconds);
		}

		// Modules, read before any thread is suspended (the walk itself takes no lock and allocates nothing).
		struct Module
		{
			std::uintptr_t                 base{}, end{};
			const RUNTIME_FUNCTION*        pdata{};
			std::size_t                    count{};
			std::array<char, 64>           name{};
		};
		std::array<Module, 512> g_mods;
		std::size_t             g_modCount = 0;

		void ReadModules()
		{
			HMODULE    handles[512]{};
			DWORD      need = 0;
			const auto proc = GetCurrentProcess();
			g_modCount = 0;
			if (!K32EnumProcessModules(proc, handles, sizeof handles, &need)) {
				return;
			}
			const auto n = (std::min<std::size_t>)(need / sizeof(HMODULE), g_mods.size());
			for (std::size_t i = 0; i < n; ++i) {
				MODULEINFO info{};
				if (!K32GetModuleInformation(proc, handles[i], &info, sizeof info)) {
					continue;
				}
				auto& m = g_mods[g_modCount++];
				m = {};
				m.base = reinterpret_cast<std::uintptr_t>(info.lpBaseOfDll);
				m.end = m.base + info.SizeOfImage;
				char path[MAX_PATH]{};
				K32GetModuleBaseNameA(proc, handles[i], path, MAX_PATH);
				strncpy_s(m.name.data(), m.name.size(), path, _TRUNCATE);
				const auto* dos = reinterpret_cast<const IMAGE_DOS_HEADER*>(m.base);
				if (dos->e_magic != IMAGE_DOS_SIGNATURE) {
					continue;
				}
				const auto* nt = reinterpret_cast<const IMAGE_NT_HEADERS64*>(m.base + dos->e_lfanew);
				const auto& dir = nt->OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_EXCEPTION];
				if (dir.VirtualAddress && dir.Size) {
					m.pdata = reinterpret_cast<const RUNTIME_FUNCTION*>(m.base + dir.VirtualAddress);
					m.count = dir.Size / sizeof(RUNTIME_FUNCTION);
				}
			}
		}

		const Module* ModuleAt(std::uintptr_t a_addr)
		{
			for (std::size_t i = 0; i < g_modCount; ++i) {
				if (a_addr >= g_mods[i].base && a_addr < g_mods[i].end) {
					return &g_mods[i];
				}
			}
			return nullptr;
		}

		const RUNTIME_FUNCTION* EntryFor(const Module& a_mod, std::uintptr_t a_addr)
		{
			const auto rva = static_cast<DWORD>(a_addr - a_mod.base);
			std::size_t lo = 0, hi = a_mod.count;
			while (lo < hi) {
				const auto mid = (lo + hi) / 2;
				const auto& f = a_mod.pdata[mid];
				if (rva < f.BeginAddress) {
					hi = mid;
				} else if (rva >= f.EndAddress) {
					lo = mid + 1;
				} else {
					return &f;
				}
			}
			return nullptr;
		}

		std::string Sym(std::uintptr_t a_addr)
		{
			if (const auto* m = ModuleAt(a_addr)) {
				return std::format("{}+{:07X}", m->name.data(), a_addr - m->base);
			}
			return std::format("{:016X}", a_addr);
		}

		bool Readable(std::uintptr_t a_addr, std::size_t a_len)
		{
			MEMORY_BASIC_INFORMATION mbi{};
			if (!VirtualQuery(reinterpret_cast<LPCVOID>(a_addr), &mbi, sizeof mbi) || mbi.State != MEM_COMMIT ||
				(mbi.Protect & (PAGE_NOACCESS | PAGE_GUARD)) || !(mbi.Protect & (PAGE_READONLY | PAGE_READWRITE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY))) {
				return false;
			}
			return a_addr + a_len <= reinterpret_cast<std::uintptr_t>(mbi.BaseAddress) + mbi.RegionSize;
		}

		// One unwind step under SEH (POD only: no C++ unwinding in this function).
		bool UnwindStep(std::uintptr_t a_base, const RUNTIME_FUNCTION* a_fe, CONTEXT* a_ctx)
		{
			__try {
				PVOID   handlerData = nullptr;
				DWORD64 establisher = 0;
				RtlVirtualUnwind(UNW_FLAG_NHANDLER, a_base, a_ctx->Rip, const_cast<PRUNTIME_FUNCTION>(a_fe), a_ctx, &handlerData, &establisher, nullptr);
				return true;
			} __except (EXCEPTION_EXECUTE_HANDLER) {
				return false;
			}
		}

		struct Walk
		{
			DWORD                        tid{};
			bool                         ok{};
			std::array<std::uintptr_t, 48> frames{};
			std::size_t                  n{};
			std::array<std::uintptr_t, 40> scan{};  // code addresses found on the raw stack (probable return addresses)
			std::size_t                  scanN{};
			std::uintptr_t               rsp{};
		};

		// Suspends a thread, walks it, resumes it. Nothing allocates or locks while it's suspended.
		void WalkThread(DWORD a_tid, Walk& a_out, std::size_t a_maxFrames, bool a_scan)
		{
			a_out = {};
			a_out.tid = a_tid;
			const HANDLE h = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION, FALSE, a_tid);
			if (!h) {
				return;
			}
			if (SuspendThread(h) != static_cast<DWORD>(-1)) {
				CONTEXT ctx{};
				ctx.ContextFlags = CONTEXT_FULL;
				if (GetThreadContext(h, &ctx)) {
					a_out.ok = true;
					a_out.rsp = ctx.Rsp;
					if (a_scan) {
						for (std::uintptr_t p = ctx.Rsp; p < ctx.Rsp + 0x4000 && a_out.scanN < a_out.scan.size(); p += 8) {
							if ((p & 0xFFF) == 0 || p == ctx.Rsp) {
								if (!Readable(p, 8)) {
									break;
								}
							}
							const auto v = *reinterpret_cast<const std::uintptr_t*>(p);
							if (const auto* m = ModuleAt(v); m && m->pdata && EntryFor(*m, v)) {
								a_out.scan[a_out.scanN++] = v;
							}
						}
					}
					for (std::size_t i = 0; i < a_maxFrames && ctx.Rip; ++i) {
						a_out.frames[a_out.n++] = ctx.Rip;
						const auto* m = ModuleAt(ctx.Rip);
						const auto* fe = (m && m->pdata) ? EntryFor(*m, ctx.Rip) : nullptr;
						if (fe) {
							if (!UnwindStep(m->base, fe, &ctx)) {
								break;
							}
						} else {  // a leaf (or code with no unwind data): the return address is on top
							if (!Readable(ctx.Rsp, 8)) {
								break;
							}
							ctx.Rip = *reinterpret_cast<const DWORD64*>(ctx.Rsp);
							ctx.Rsp += 8;
						}
					}
				}
				ResumeThread(h);
			}
			CloseHandle(h);
		}

		std::array<Walk, 256> g_walks;

		void Write(const std::string& a_text)
		{
			{
				std::ofstream out(g_path, std::ios::app);
				out << a_text;
			}
			std::size_t start = 0;
			while (start < a_text.size()) {
				const auto end = a_text.find('\n', start);
				const auto line = a_text.substr(start, end == std::string::npos ? std::string::npos : end - start);
				if (!line.empty()) {
					logger::warn("hang: {}", line);
				}
				if (end == std::string::npos) {
					break;
				}
				start = end + 1;
			}
		}

		std::string StateText()
		{
			std::string out;
			std::unique_lock l(g_stateLock, std::defer_lock);
			if (!l.try_lock_for(std::chrono::milliseconds(300))) {
				return "  (our state lock is held: the game thread hung inside a state note?)\n";
			}
			for (auto& [k, v] : g_notes) {
				out += std::format("  {}: {}\n", k, v);
			}
			out += std::format("  last {} story commands (oldest first):\n", g_story.size());
			for (auto& s : g_story) {
				out += "    " + s + "\n";
			}
			return out;
		}

		// m7h: the game thread waited in Main::Update (SkyrimVR.exe+05BB1A3) on the frame's jobs while the Garbage job
		// (Job_Garbage +0649B10 -> GarbageCollector +05B2121) spun on the collector's reentrant lock (Mutex::Lock1 +014340A):
		// the lock at [[SkyrimVR.exe+1F83210]+0x10] (VR 1.4.15), owner thread id then count.
		std::string GarbageLock()
		{
			if (!REL::Module::IsVR()) {
				return "n/a";
			}
			const auto slot = REL::Module::get().base() + 0x1F83210;
			if (!Readable(slot, 8)) {
				return "unreadable";
			}
			const auto gc = *reinterpret_cast<const std::uintptr_t*>(slot);
			if (!gc || !Readable(gc + 0x10, 8)) {
				return std::format("collector {:X} unreadable", gc);
			}
			const auto lock = *reinterpret_cast<const std::uintptr_t*>(gc + 0x10);
			if (!lock || !Readable(lock, 8)) {
				return std::format("lock {:X} unreadable", lock);
			}
			const auto* w = reinterpret_cast<const volatile DWORD*>(lock);
			return std::format("owner thread {} count {}", static_cast<unsigned>(w[0]), static_cast<unsigned>(w[1]));
		}

		void Report(int a_k, double a_secs)
		{
			ReadModules();
			const DWORD self = GetCurrentThreadId(), mainTid = g_mainTid;
			std::string out = std::format("=== {} hang report {}: game thread {} has not beaten for {:.1f} s; our frame step: {}{} ===\n",
				Clock(), a_k, mainTid, a_secs, g_where.load(), g_menuPause ? " (loading screen / main menu up)" : "");
			if (auto* ui = RE::UI::GetSingleton(); ui && ui->numPausesGame > 0) {
				out += std::format("({} menu(s) pausing the game are open)\n", ui->numPausesGame);
			}
			Walk& main = g_walks[0];
			WalkThread(mainTid, main, main.frames.size(), true);
			out += std::format("game thread {} (rsp {:016X}){}:\n", mainTid, main.rsp, main.ok ? "" : " (couldn't read its context)");
			for (std::size_t i = 0; i < main.n; ++i) {
				out += std::format("  #{:02} {}\n", i, Sym(main.frames[i]));
			}
			out += "  code addresses on its stack (rsp up):";
			for (std::size_t i = 0; i < main.scanN; ++i) {
				out += (i % 4 == 0 ? "\n    " : "  ") + Sym(main.scan[i]);
			}
			out += "\ngarbage collector lock: " + GarbageLock();
			out += "\nour state:\n" + StateText();
			if (a_k == 1) {  // the other threads once (who holds what the game thread waits on)
				std::size_t nw = 1;
				if (const HANDLE snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0); snap != INVALID_HANDLE_VALUE) {
					std::array<DWORD, 255> tids{};
					std::size_t            nt = 0;
					THREADENTRY32          te{ sizeof te };
					for (BOOL more = Thread32First(snap, &te); more && nt < tids.size(); more = Thread32Next(snap, &te)) {
						if (te.th32OwnerProcessID == GetCurrentProcessId() && te.th32ThreadID != self && te.th32ThreadID != mainTid) {
							tids[nt++] = te.th32ThreadID;
						}
					}
					CloseHandle(snap);
					for (std::size_t i = 0; i < nt && nw < g_walks.size(); ++i) {
						WalkThread(tids[i], g_walks[nw++], 24, false);
					}
				}
				out += std::format("other threads ({}):\n", nw - 1);
				for (std::size_t w = 1; w < nw; ++w) {
					const auto& t = g_walks[w];
					out += std::format("  thread {}{}:", t.tid, t.ok ? "" : " (no context)");
					for (std::size_t i = 0; i < t.n; ++i) {
						out += " " + Sym(t.frames[i]);
					}
					out += "\n";
				}
			}
			Write(out);
		}

		DWORD WINAPI WatchThread(LPVOID)
		{
			int          reports = 0;
			std::int64_t nextAt = 0;
			for (;;) {
				Sleep(1000);
				try {
					const auto last = g_lastBeat.load();
					if (!last || !g_mainTid) {
						continue;  // not in a game yet
					}
					static const double limit = (std::max)(3, static_cast<int>(GetPrivateProfileIntA("Watchdog", "Seconds", 10, "Data/SKSE/Plugins/ShieldKin.ini")));
					const double        secs = (NowMs() - last) / 1000.0;
					// (a menu that pauses the game, e.g. a GiftMenu, stops PlayerCharacter::Update too: m7j's false report)
					auto*               ui = RE::UI::GetSingleton();
					const bool          paused = g_menuPause || (ui && ui->numPausesGame > 0);
					const double        allowed = paused ? (std::max)(limit, 120.0) : limit;
					if (secs < allowed) {
						if (reports) {
							Write(std::format("=== {} the game thread beat again after {} hang report(s) ===\n", Clock(), reports));
							reports = 0;
						}
						continue;
					}
					if (reports == 0 || NowMs() >= nextAt) {
						Report(++reports, secs);
						nextAt = NowMs() + 30000;
					}
				} catch (...) {
				}
			}
		}
	}

	void Start()
	{
		static bool started = false;
		if (started) {
			return;
		}
		started = true;
		if (auto dir = logger::log_directory()) {
			g_path = *dir / "ShieldKin-hang.txt";
		} else {
			g_path = "ShieldKin-hang.txt";
		}
		if (const auto h = CreateThread(nullptr, 0, WatchThread, nullptr, 0, nullptr)) {
			CloseHandle(h);
			logger::info("watchdog: watching the game thread (report to {})", g_path.string());
		}
	}

	void Beat()
	{
		if (!g_mainTid) {
			g_mainTid = GetCurrentThreadId();
		}
		g_lastBeat = NowMs();
	}

	void Where(const char* a_step) { g_where = a_step; }

	void SetMenuPause(bool a_paused) { g_menuPause = a_paused; }

	void Note(std::string_view a_key, std::string a_text)
	{
		std::unique_lock l(g_stateLock, std::defer_lock);
		if (l.try_lock_for(std::chrono::milliseconds(50))) {
			g_notes[std::string(a_key)] = std::move(a_text);
		}
	}

	void Story(std::string a_line)
	{
		std::unique_lock l(g_stateLock, std::defer_lock);
		if (l.try_lock_for(std::chrono::milliseconds(50))) {
			g_story.push_back(Clock() + " " + std::move(a_line));
			while (g_story.size() > 50) {
				g_story.pop_front();
			}
		}
	}
}
