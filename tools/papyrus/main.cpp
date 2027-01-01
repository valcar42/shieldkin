// shieldkin-papyrus: runs Skyrim's original quest scripts on the server-side runtime, without the game.
//   --coverage            run every stage fragment of every quest; report how many run cleanly and
//                         which natives/errors block the rest (the porting scoreboard)
//   --quest <EDID|hex>    cold run: start the quest and set its stages in order; print the timeline
//   --placeholders        also list every placeholder alias fill ("placeholder <quest> <alias>")
//   --errors              with --coverage: list every fragment's script errors ("error <quest> <stage> <message>")
//   --trace <file>        with --coverage: one line per fragment (the differential oracle the Rust port is checked
//                         against): "<quest> <stage> <script>.<function> | <hash of its events and counts> | <error
//                         kinds> | <unbound natives>"
// Inputs come from the player's own game files (tools/re: bsa.py extract, quest_catalog.py --bindings).
//   shieldkin-papyrus --scripts <dir of .pex> --bindings <bindings.txt> [--world world.txt] (--coverage | --quest MS13)

#include "sk/papyrus/Model.h"

#include <algorithm>
#include <cstdio>
#include <cstring>
#include <fstream>
#include <iterator>
#include <map>
#include <regex>
#include <set>

using namespace sk::papyrus;

namespace
{
	// "Script.Fn: cannot call X() on a None object (origin)" -> "cannot call X() on a None object" (one kind per call).
	std::string NormalizeError(const std::string& a_e)
	{
		auto e = a_e.substr(a_e.find(": ") == std::string::npos ? 0 : a_e.find(": ") + 2);
		if (const auto o = e.find(" ("); o != std::string::npos) e.resize(o);
		static const std::regex num("[0-9A-F]{8}|-?[0-9]+");
		return std::regex_replace(e, num, "#");
	}

	void Settle(Model& a_model, Vm& a_vm, double& a_now, double a_maxSeconds)
	{
		for (double end = a_now + a_maxSeconds; (!a_vm.Idle() || a_model.HasTimers()) && a_now < end;) {
			a_now += 1.0;
			a_vm.Tick(a_now);
			a_model.Tick(a_vm, a_now);
		}
	}

	// A fresh world for one quest's run (coverage runs each quest on its own).
	void Fresh(Model& a_model, Vm& a_vm)
	{
		a_model.quests.clear(), a_model.refs.clear(), a_model.events.clear(), a_model.timers.clear(), a_model.losWatches.clear();
		a_model.globals.clear();
		for (auto& [g, v] : a_model.world.globals) a_model.globals.emplace(g, v);
		a_vm.Reset();
	}

	// Starts a quest the way the game would (through its story event) when the Story Manager tree is
	// loaded and an event reaches it; otherwise cold (event-filled aliases then get placeholders).
	void StartQuest(Model& a_model, Vm& a_vm, std::uint32_t a_quest)
	{
		if (!a_model.StartFromStory(a_vm, a_quest)) a_model.Start(a_vm, a_quest);
	}
}

int main(int argc, char** argv)
{
	std::string scripts, bindingsPath, quest, worldPath, tracePath;
	bool        coverage = false, listPlaceholders = false, listErrors = false;
	for (int i = 1; i < argc; ++i) {
		auto arg = [&](const char* n) { return !std::strcmp(argv[i], n) && i + 1 < argc; };
		if (arg("--scripts")) scripts = argv[++i];
		else if (arg("--bindings")) bindingsPath = argv[++i];
		else if (arg("--quest")) quest = argv[++i];
		else if (arg("--world")) worldPath = argv[++i];
		else if (arg("--trace")) tracePath = argv[++i];
		else if (!std::strcmp(argv[i], "--coverage")) coverage = true;
		else if (!std::strcmp(argv[i], "--placeholders")) listPlaceholders = true;
		else if (!std::strcmp(argv[i], "--errors")) listErrors = true;
	}
	if (scripts.empty() || bindingsPath.empty() || (!coverage && quest.empty())) {
		std::fprintf(stderr, "usage: %s --scripts <dir> --bindings <file> (--coverage | --quest <EDID|hex>)\n", argv[0]);
		return 1;
	}
	Model       model;
	std::string err;
	if (!model.LoadBindings(bindingsPath, &err)) {
		std::fprintf(stderr, "%s\n", err.c_str());
		return 1;
	}
	Vm vm(model, [&](const std::string& n) -> std::optional<std::vector<std::uint8_t>> {
		std::ifstream f(scripts + "/" + n + ".pex", std::ios::binary);
		if (!f) return std::nullopt;
		return std::vector<std::uint8_t>(std::istreambuf_iterator<char>(f), {});
	});
	if (!worldPath.empty() && !model.LoadWorld(worldPath, &err)) {
		std::fprintf(stderr, "%s\n", err.c_str());
		return 1;
	}
	model.BindNatives(vm);
	double now = 0.0;

	if (coverage) {
		model.runFragments = false;  // each fragment on its own: a failure is attributed to that fragment
		std::size_t total = 0, clean = 0, unboundOnly = 0, withErrors = 0, missing = 0, questsClean = 0, questsTotal = 0;
		std::map<std::string, std::size_t> blockers, errorKinds;  // native -> fragments it blocks; error -> fragments
		std::vector<std::string>           errorLines;
		// With the Story Manager tree, a first pass collects the story events scripts send (with their real
		// data: the Civil War's cities, the radiant quests' targets) so the scored pass can start the quests
		// they start through them.
		std::string trace;
		for (int pass = model.storyNodes.empty() ? 1 : 0; pass < 2; ++pass) {
			trace.clear();
			if (pass == 1 && !model.storyNodes.empty()) {
				total = clean = unboundOnly = withErrors = missing = questsClean = questsTotal = 0;
				blockers.clear(), errorKinds.clear(), errorLines.clear();
				model.storyStarts = 0, model.placeholders = 0, model.placeholderAliases.clear(), model.fillsByKind.clear();
				model.conditionsUnknown.clear(), model.failedBy.clear(), model.fillNoCandidates = model.fillNoneMatched = 0;
				vm.stats = {}, vm.errors.clear();
			}
			for (auto& [form, b] : model.bindings) {
				if (b.fragments.empty()) continue;
				++questsTotal;
				Fresh(model, vm);
				StartQuest(model, vm, form);
				Settle(model, vm, now, 30);
				bool questClean = true;
				for (const auto& f : b.fragments) {
					++total;
					const auto before = vm.stats;
					const auto errBefore = vm.errors.size();
					const auto eventsBefore = model.events.size();
					const auto name = b.editorId + " " + std::to_string(f.stage) + " " + f.script + "." + f.function;
					model.SetStage(vm, form, f.stage);
					if (!vm.Call({ form, -1 }, f.script, f.function)) {
						++missing;
						questClean = false;
						trace += name + " | missing\n";
						continue;
					}
					Settle(model, vm, now, 120);
					const auto unbound = vm.stats.unbound - before.unbound;
					const auto errors = vm.stats.errors - before.errors;
					std::set<std::string> fragBlockers;
					for (auto& [n, c] : vm.stats.unboundByName) {
						auto it = before.unboundByName.find(n);
						if (c > (it == before.unboundByName.end() ? 0 : it->second)) fragBlockers.insert(n);
					}
					for (auto& n : fragBlockers) ++blockers[n];
					std::set<std::string> kinds;
					for (std::size_t k = errBefore; k < vm.errors.size(); ++k) {
						kinds.insert(NormalizeError(vm.errors[k]));
						if (listErrors) errorLines.push_back("error " + b.editorId + " " + std::to_string(f.stage) + " " + vm.errors[k]);
					}
					for (auto& k : kinds) ++errorKinds[k];
					if (!tracePath.empty()) {
						std::uint64_t h = 0xcbf29ce484222325ull;  // FNV-1a over the fragment's events and counts
						auto          feed = [&h](const std::string& a_s) {
							for (unsigned char ch : a_s) h = (h ^ ch) * 0x100000001b3ull;
						};
						for (std::size_t k = eventsBefore; k < model.events.size(); ++k) feed(model.events[k] + "\n");
						feed("ins=" + std::to_string(vm.stats.instructions - before.instructions) + " nat=" +
							 std::to_string(vm.stats.nativeCalls - before.nativeCalls) + "\n");
						char hex[20];
						std::snprintf(hex, sizeof hex, "%016llx", static_cast<unsigned long long>(h));
						std::string ks, us;
						for (auto& k : kinds) ks += (ks.empty() ? "" : ";") + k;
						for (auto& n : fragBlockers) us += (us.empty() ? "" : ",") + n;
						trace += name + " | " + hex + " | " + ks + " | " + us + "\n";
					}
					vm.errors.resize(errBefore);  // the VM keeps only the first 1,000: leave room for every fragment's
					if (!unbound && !errors) ++clean;
					else if (!errors) ++unboundOnly;
					else ++withErrors;
					questClean = questClean && !unbound && !errors;
				}
				questsClean += questClean;
				vm.errors.clear();
			}
		}
		if (!tracePath.empty()) {
			if (std::FILE* tf = std::fopen(tracePath.c_str(), "wb")) {
				std::fwrite(trace.data(), 1, trace.size(), tf);
				std::fclose(tf);
			}
		}
		std::printf("fragments: %zu; clean %zu (%.1f%%), only unbound natives %zu, script errors %zu, missing %zu\n", total, clean,
			100.0 * clean / std::max<std::size_t>(total, 1), unboundOnly, withErrors, missing);
		std::printf("quests with every fragment clean: %zu of %zu (%.1f%%); %llu instructions, %llu native calls; %llu placeholder alias fills\n",
			questsClean, questsTotal, 100.0 * questsClean / std::max<std::size_t>(questsTotal, 1),
			static_cast<unsigned long long>(vm.stats.instructions), static_cast<unsigned long long>(vm.stats.nativeCalls),
			static_cast<unsigned long long>(model.placeholders));
		if (!model.storyNodes.empty()) {
			std::printf("Story Manager: %zu nodes, %zu story events sent by scripts; %llu quests started through their story event\n",
				model.storyNodes.size(), model.storyEventsSent.size(), static_cast<unsigned long long>(model.storyStarts));
		}
		std::printf("alias fills:");
		for (auto& [k, n] : model.fillsByKind) std::printf(" %s %llu;", k.c_str(), static_cast<unsigned long long>(n));
		std::printf("\nconditions fills that failed: no candidates %llu, none matched %llu (first failing:", static_cast<unsigned long long>(model.fillNoCandidates),
			static_cast<unsigned long long>(model.fillNoneMatched));
		for (auto& [f, n] : model.failedBy) std::printf(" #%u x%llu", f, static_cast<unsigned long long>(n));
		std::printf(")\nconditions not implemented yet (evaluated as true):");
		std::vector<std::pair<std::uint16_t, std::uint64_t>> unk(model.conditionsUnknown.begin(), model.conditionsUnknown.end());
		std::sort(unk.begin(), unk.end(), [](auto& a, auto& b) { return a.second > b.second; });
		for (std::size_t k = 0; k < unk.size() && k < 12; ++k) std::printf(" #%u x%llu;", unk[k].first, static_cast<unsigned long long>(unk[k].second));
		std::printf("\n");
		std::vector<std::pair<std::string, std::size_t>> top(blockers.begin(), blockers.end());
		std::sort(top.begin(), top.end(), [](auto& a, auto& b) { return a.second > b.second; });
		std::printf("\nunbound natives by fragments blocked (%zu distinct):\n", top.size());
		for (std::size_t k = 0; k < top.size() && k < 60; ++k) std::printf("  %5zu  %s\n", top[k].second, top[k].first.c_str());
		std::vector<std::pair<std::string, std::size_t>> errs(errorKinds.begin(), errorKinds.end());
		std::sort(errs.begin(), errs.end(), [](auto& a, auto& b) { return a.second > b.second; });
		std::printf("\nscript errors by fragments affected:\n");
		for (std::size_t k = 0; k < errs.size() && k < 15; ++k) std::printf("  %5zu  %s\n", errs[k].second, errs[k].first.c_str());
		if (listPlaceholders) {
			for (auto& [q, a] : model.placeholderAliases) std::printf("placeholder %08X %d\n", q, a);
		}
		for (auto& e : errorLines) std::printf("%s\n", e.c_str());
		return 0;
	}

	// Cold run of one quest: start it, then set every stage that has a fragment, in order.
	std::uint32_t form = 0;
	for (auto& [f, b] : model.bindings) {
		if (!strcasecmp(b.editorId.c_str(), quest.c_str())) form = f;
	}
	if (!form) form = static_cast<std::uint32_t>(std::strtoul(quest.c_str(), nullptr, 16));
	auto it = model.bindings.find(form);
	if (it == model.bindings.end()) {
		std::fprintf(stderr, "no scripted quest %s\n", quest.c_str());
		return 1;
	}
	std::set<std::int32_t> stages;
	for (auto& f : it->second.fragments) stages.insert(f.stage);
	StartQuest(model, vm, form);
	Settle(model, vm, now, 30);
	for (auto s : stages) {
		if (!model.quests[form].done.count(s)) {
			model.SetStage(vm, form, s);
			Settle(model, vm, now, 120);
		}
	}
	for (auto& e : model.events) std::printf("%s\n", e.c_str());
	std::printf("-- %zu events; %llu instructions; %llu natives (%llu unbound); %llu script errors; %llu placeholder fills\n", model.events.size(),
		static_cast<unsigned long long>(vm.stats.instructions), static_cast<unsigned long long>(vm.stats.nativeCalls),
		static_cast<unsigned long long>(vm.stats.unbound), static_cast<unsigned long long>(vm.stats.errors),
		static_cast<unsigned long long>(model.placeholders));
	for (auto& [n, c] : vm.stats.unboundByName) std::printf("   unbound %s x%llu\n", n.c_str(), static_cast<unsigned long long>(c));
	for (std::size_t k = 0; k < vm.errors.size() && k < 10; ++k) std::printf("   error %s\n", vm.errors[k].c_str());
	if (listPlaceholders) {
		for (auto& [q, a] : model.placeholderAliases) std::printf("placeholder %08X %d\n", q, a);
	}
	return 0;
}
