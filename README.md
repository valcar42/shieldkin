# ShieldKin

[![ShieldKin: co-op for Skyrim VR. A dragon flies over two players near the Western Watchtower.](docs/assets/img/banner.jpg)](https://valcar42.github.io/shieldkin/)

Co-op for Skyrim VR. Two or three players share one world, and one of them runs the server.

**Alpha.** Act 1 of the main quest is the part that works. It has been played only by test bots on Linux through Proton: no person has played it in a headset yet, and it has not been run on Windows. Testers are wanted.

## Links

Every official ShieldKin page. The same list, as a page: https://valcar42.github.io/shieldkin/links.html

| What | Where |
|---|---|
| Download, install steps and known problems | https://www.nexusmods.com/skyrimspecialedition/mods/207050 (Nexus Mods, Skyrim Special Edition section, "ShieldKin - Skyrim VR Co-op (Alpha)") |
| Discord: testers, install help, finding a party | https://discord.gg/cSpeXK6rcV |
| The alpha trailer | https://youtu.be/0p7fAy4crSY |
| YouTube: trailers, releases, the making of | https://www.youtube.com/@ShieldKinCoop |
| Web page | https://valcar42.github.io/shieldkin/ |
| Roadmap | https://valcar42.github.io/shieldkin/roadmap.html |
| The server program, the game plugin and this source | [Releases](https://github.com/valcar42/shieldkin/releases) |
| Report a bug or ask for a feature | [Open an issue](https://github.com/valcar42/shieldkin/issues/new/choose): there is a short form for each |
| What changed in each version | [CHANGELOG.md](CHANGELOG.md) |

## What is in this repository

The source of version 0.1.6, as required by its licence. `SOURCE-README.txt` says what each folder is and how the programs are built. The game plugin is C++ (an SKSEVR plugin); the server is Rust. No game files are included: the server builds its data from your own copy of Skyrim VR.

## Licence

GPL-3.0-or-later. See `LICENSE` and `THIRD_PARTY_NOTICES.md`.
