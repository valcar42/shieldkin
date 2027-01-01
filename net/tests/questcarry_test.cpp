// The game's side of the campaign's quest items (sk/net/QuestCarry.h; server-rs/src/questitems.rs). Asserts stay on in Release builds.
#undef NDEBUG
#include "sk/net/QuestCarry.h"

#include <cassert>
#include <cstdio>

using namespace sk::net::qitem;

int main()
{
	const std::string pid = "aaaaaaaaaaaaaaa1";
	// the server's want parses; junk does not
	{
		const auto w = ParseWant("000E5DA3 1 4 q:000D3E79/3 handover");
		assert(w && w->form == 0xE5DA3 && w->n == 1 && w->gen == 4 && w->meta == "q:000D3E79/3" && w->why == "handover");
		const auto z = ParseWant("000E5DA3 0 5 - stale");
		assert(z && z->n == 0 && z->meta.empty());
		assert(!ParseWant("000E5DA3 2 5 - stale") && !ParseWant("E5DA3 1 1 - x") && !ParseWant("000E5DA3 1") && !ParseWant("zzzzzzzz 1 1 - x"));
	}
	// a pickup before the campaign is known goes untagged; once the server named it, the item carries the campaign's tag
	{
		Carry c;
		assert(c.Report(pid, true, { { 0xE5DA3, "q:000D3E79/3" } }) == pid + " load 000E5DA3@-@q:000D3E79/3");
		c.OnCamp("First_Run");
		assert(c.Report(pid, false, { { 0xE5DA3, "q:000D3E79/3" } }) == pid + " live 000E5DA3@-@q:000D3E79/3");  // (the first report after camp)
		assert(c.Report(pid, false, { { 0xE5DA3, "" } }) == pid + " live 000E5DA3@First_Run@-");
		// the tags go into the save and come back with it; an item no longer held loses its tag
		const auto saved = c.SaveText();
		assert(saved == "000E5DA3 First_Run\n");
		// the same save loaded into another campaign: the item is reported as First_Run's (the server there takes it back)
		Carry d;
		d.LoadText(saved);
		d.OnCamp("Second_Run");
		assert(d.Report(pid, true, { { 0xE5DA3, "" } }) == pid + " load 000E5DA3@First_Run@-");
		assert(d.Report(pid, false, {}) == pid + " live" && d.SaveText().empty());
	}
	// a realm names no campaign: nothing is tagged there
	{
		Carry r;
		r.OnCamp("-");
		assert(!r.HaveCamp());
		r.Report(pid, false, { { 0x1397D, "" } });
		assert(r.SaveText().empty());
	}
	std::printf("questcarry: the want and report lines, campaign tags kept across a save, another campaign's tag kept: ok\n");
	return 0;
}
