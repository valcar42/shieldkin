#include "Senses.h"
#include "StatePipe.h"
#include "Gates.h"
#include "Npcs.h"
#include "PuppetRules.h"

#include <atomic>
#include <chrono>
#include <cmath>
#include <filesystem>
#include <fstream>
#include <mutex>
#include <numbers>
#include <unordered_map>
#include <vector>

// The frame (little-endian, packed), as tools/linux/brain_play.py reads it. Written kHz times a second (the sim's
// decision rate, tools/train/timing.py): the body, touch, people, things and sounds fresh each time; the sight image
// cast every kSightEvery writes, over the rendered frames of kSightLag writes, and published with the first write
// after it's done (so it's ~kSightLag writes old, as the sim's is).
//   header (232 bytes): "SKS1", version (2), t (ms since the epoch), frame, cast time (us, of the last image);
//     feet (x, y, z), body yaw, head yaw, head pitch (compass radians: 0 = north, clockwise; pitch up positive);
//     on the ground, weapon drawn, sneaking, pad; health, stamina (fractions), the ground below (feet-relative z of
//     the first down ray's hit, -300 = nothing); touch[38] as the sim's block (distances /200, then the six down
//     rays' heights /300, -1 nothing, 1 blocked); counts of people, things, sounds, pad; the sight image's number
//     and its age (ms from the pose it was cast from to t)
//   sight depth  float[36*64] (linear along the view axis /4000, 1 = nothing; row 0 at the top)
//   sight labels uint8[36*64] (0 nothing, 1 world, 2 usable, 3 person, 4 hostile, 5 guide; 6, the goal, is the bridge's;
//                7 hazard: the ray crosses a hazard's box before what it hits, or hits inside one, as tools/train/hazards.py)
//   people  {id u32, pos f32[3], health f32, hostile, combat, guide, dead u8}   (actors within 4000)
//   things  {id u32, pos f32[3], kind u8 (door, activator, item, container, furniture), pad[3]}  (within 2000)
//   sounds  {pos f32[3], volume f32, category u8 (voice, combat, footsteps, creature, fire, other), pad[3]}
namespace shieldkin::senses
{
	namespace
	{
		constexpr int   kW = 64, kH = 36;
		constexpr float kRange = 4000.0f, kTouch = 200.0f, kEye = 120.0f;
		// tools/train/timing.py: HZ, SIGHT_EVERY, SIGHT_LAG (keep them equal)
		constexpr float kHz = 18.0f;
		constexpr int   kSightEvery = 3, kSightLag = 2;
		// The image is cast a few rows a rendered frame, done in ~80% of kSightLag writes (at 90 fps: ~5 rows a frame)
		// tools/train/hazards.py: the fire damage boxes' base (dunCGFireDamageTriggerBox), a placed fire's box, how
		// many (the nearest, within the things' range) are drawn into sight
		constexpr RE::FormID kFireBoxBase = 0x0010E4B1;
		constexpr float      kPlacedFireHalf = 64.0f, kNear = 2000.0f;
		constexpr std::size_t kHazards = 8;

#pragma pack(push, 1)
		struct Header
		{
			char          magic[4]{ 'S', 'K', 'S', '1' };
			std::uint32_t version{ 2 };
			std::uint64_t t{ 0 };
			std::uint32_t frame{ 0 };
			std::uint32_t castUs{ 0 };
			float         feet[3]{};
			float         bodyYaw{ 0 }, headYaw{ 0 }, pitch{ 0 };
			std::uint8_t  grounded{ 0 }, weapon{ 0 }, sneaking{ 0 }, pad{ 0 };
			float         health{ 1 }, stamina{ 1 }, below{ -300 };
			float         touch[38]{};
			std::uint16_t nPeople{ 0 }, nThings{ 0 }, nSounds{ 0 }, pad2{ 0 };
			std::uint32_t sightFrame{ 0 }, sightAgeMs{ 0 };
		};
		struct Person
		{
			std::uint32_t id;
			float         pos[3];
			float         health;
			std::uint8_t  hostile, combat, guide, dead;
		};
		struct Thing
		{
			std::uint32_t id;
			float         pos[3];
			std::uint8_t  kind, pad[3];
		};
		struct Sound
		{
			float        pos[3];
			float        volume;
			std::uint8_t cat, pad[3];
		};
#pragma pack(pop)
		static_assert(sizeof(Header) == 232);
		// A hazard's box: centre, frame (local = (p - c) * m, row vector; geometry.ref_matrix), half extents
		struct Box
		{
			RE::NiPoint3 c;
			float        m[3][3];
			RE::NiPoint3 h;
		};
		static_assert(sizeof(Person) == 24 && sizeof(Thing) == 20 && sizeof(Sound) == 20);

		bool        g_on = false;
		std::string g_path;
		float       g_clock = 0.0f;
		int         g_row = -1;  // the next sight row of the image being cast; -1 = none being cast
		Header      g_head;
		float       g_depth[kH * kW], g_depthWork[kH * kW];      // the published image, the one being cast
		std::uint8_t g_label[kH * kW], g_labelWork[kH * kW];
		bool        g_workDone = false;
		std::uint64_t g_workT = 0, g_sightT = 0;  // when the image's pose was taken (being cast, published)
		std::uint32_t g_sightFrames = 0, g_ticks = 0, g_lastStart = 0;
		std::vector<Person> g_people;
		std::vector<std::pair<RE::NiPoint3, std::uint8_t>> g_near, g_seen;  // the nearest 8 people (within 3000): drawn as cylinders
		std::vector<Box> g_boxes, g_seenBoxes;  // hazards near (this write's), drawn into the image being cast
		bool         g_boxLogged = false;
		RE::NiPoint3 g_eye, g_axis;
		float        g_cy = 1, g_sy = 0, g_cp = 1, g_sp = 0;
		std::uint64_t g_castUs = 0, g_workUs = 0;
		std::uint32_t g_frames = 0;

		std::uint64_t NowMs() { return std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::system_clock::now().time_since_epoch()).count(); }

		// -- ray casts against the collision world
		struct Hit
		{
			float               t;  // distance along the ray; the length if nothing
			RE::TESObjectREFR*  ref;
			bool                hit;
		};

		std::uint32_t Filter(RE::PlayerCharacter* a_player, RE::COL_LAYER a_layer)
		{
			RE::CFilter f{};
			a_player->GetCollisionFilterInfo(f);
			return (f.filter & 0xFFFF0000u) | static_cast<std::uint32_t>(a_layer);  // the player's own group: never hits itself
		}

		Hit Cast(RE::bhkWorld* a_world, const RE::NiPoint3& a_from, const RE::NiPoint3& a_dir, float a_len, std::uint32_t a_filter, bool a_wantRef)
		{
			RE::bhkPickData pick;
			const float     s = RE::bhkWorld::GetWorldScale();
			const auto      to = a_from + a_dir * a_len;
			pick.rayInput.from = RE::hkVector4(a_from.x * s, a_from.y * s, a_from.z * s, 0.0f);
			pick.rayInput.to = RE::hkVector4(to.x * s, to.y * s, to.z * s, 0.0f);
			pick.rayInput.filterInfo.filter = a_filter;
			a_world->PickObject(pick);
			if (!pick.rayOutput.HasHit()) {
				return { a_len, nullptr, false };
			}
			RE::TESObjectREFR* ref = a_wantRef && pick.rayOutput.rootCollidable ? RE::TESHavokUtilities::FindCollidableRef(*pick.rayOutput.rootCollidable) : nullptr;
			return { pick.rayOutput.hitFraction * a_len, ref, true };
		}

		bool IsGuide(RE::Actor* a_actor)
		{
			const std::string_view n = a_actor->GetName() ? a_actor->GetName() : "";
			return n == "Ralof" || n == "Hadvar";
		}

		// The sim's kinds (tools/train/env.py THING_TYPES): door 0, activator 1, item 2, container 3, furniture 4; -1 not a thing
		int KindOf(RE::TESObjectREFR* a_ref)
		{
			auto* base = a_ref ? a_ref->GetBaseObject() : nullptr;
			if (!base) {
				return -1;
			}
			switch (base->GetFormType()) {
			case RE::FormType::Door:
				return 0;
			case RE::FormType::Activator:
				return a_ref->GetName() && *a_ref->GetName() ? 1 : -1;  // unnamed: effects and triggers, not used by players
			case RE::FormType::Container:
				return 3;
			case RE::FormType::Furniture:
				return 4;
			case RE::FormType::Misc:
			case RE::FormType::Weapon:
			case RE::FormType::Armor:
			case RE::FormType::AlchemyItem:
			case RE::FormType::Ingredient:
			case RE::FormType::Book:
			case RE::FormType::KeyMaster:
			case RE::FormType::Ammo:
			case RE::FormType::Flora:
			case RE::FormType::SoulGem:
			case RE::FormType::Apparatus:
			case RE::FormType::Scroll:
				return 2;
			default:
				return -1;
			}
		}

		std::uint8_t LabelOf(RE::PlayerCharacter* a_player, RE::TESObjectREFR* a_ref)
		{
			if (!a_ref) {
				return 1;
			}
			if (auto* a = a_ref->As<RE::Actor>()) {
				return IsGuide(a) ? 5 : a->IsHostileToActor(a_player) ? 4 : 3;
			}
			return KindOf(a_ref) >= 0 ? 2 : 1;
		}

		// -- hazards (tools/train/hazards.py): the fire boxes (their primitive), placed hazards (a box kPlacedFireHalf across)
		void RefMatrix(const RE::NiPoint3& a_rot, float a_m[3][3])
		{
			// geometry.ref_matrix: Rx(-rx) Ry(-ry) Rz(-rz) on column vectors, as Rx @ Ry @ Rz
			const float cx = std::cos(a_rot.x), sx = std::sin(a_rot.x), cy = std::cos(a_rot.y), sy = std::sin(a_rot.y), cz = std::cos(a_rot.z), sz = std::sin(a_rot.z);
			const float Rx[3][3]{ { 1, 0, 0 }, { 0, cx, sx }, { 0, -sx, cx } };
			const float Ry[3][3]{ { cy, 0, -sy }, { 0, 1, 0 }, { sy, 0, cy } };
			const float Rz[3][3]{ { cz, sz, 0 }, { -sz, cz, 0 }, { 0, 0, 1 } };
			float       t[3][3]{};
			for (int i = 0; i < 3; ++i)
				for (int j = 0; j < 3; ++j)
					for (int k = 0; k < 3; ++k)
						t[i][j] += Rx[i][k] * Ry[k][j];
			for (int i = 0; i < 3; ++i)
				for (int j = 0; j < 3; ++j) {
					a_m[i][j] = 0;
					for (int k = 0; k < 3; ++k)
						a_m[i][j] += t[i][k] * Rz[k][j];
				}
		}

		// The primitive box's half extents (BGSPrimitive: vtable, type u32 at 0x08, radii NiPoint3 at 0x0C), read guarded
		bool ReadPrimitive(const std::byte* a_prim, float a_out[3])
		{
			__try {
				const auto type = *reinterpret_cast<const std::uint32_t*>(a_prim + 0x08);
				const auto* r = reinterpret_cast<const float*>(a_prim + 0x0C);
				if (type != 1 || !(r[0] > 1 && r[1] > 1 && r[2] > 1 && r[0] < 1e4f && r[1] < 1e4f && r[2] < 1e4f)) {
					return false;
				}
				a_out[0] = r[0], a_out[1] = r[1], a_out[2] = r[2];
				return true;
			} __except (EXCEPTION_EXECUTE_HANDLER) {
				return false;
			}
		}

		bool PrimitiveHalf(RE::TESObjectREFR* a_ref, RE::NiPoint3& a_half)
		{
			auto* x = a_ref->extraList.GetByType<RE::ExtraPrimitive>();
			float r[3];
			if (!x || !x->primitive || !ReadPrimitive(reinterpret_cast<const std::byte*>(x->primitive), r)) {
				return false;
			}
			a_half = { r[0], r[1], r[2] };
			return true;
		}

		bool HazardBox(RE::TESObjectREFR* a_ref, Box& a_box)
		{
			auto* base = a_ref->GetBaseObject();
			if (!base) {
				return false;
			}
			const bool fireBox = base->GetFormID() == kFireBoxBase, placed = base->GetFormType() == RE::FormType::Hazard;
			if (!fireBox && !placed) {
				return false;
			}
			a_box.c = a_ref->GetPosition();
			if (placed) {
				a_box.h = { kPlacedFireHalf, kPlacedFireHalf, kPlacedFireHalf };
				RefMatrix({ 0, 0, 0 }, a_box.m);
				return true;
			}
			if (!PrimitiveHalf(a_ref, a_box.h)) {
				return false;
			}
			RefMatrix(a_ref->GetAngle(), a_box.m);
			if (!g_boxLogged) {
				g_boxLogged = true;
				logger::info("senses: fire box {:08X} at ({:.0f},{:.0f},{:.0f}) rot ({:.2f},{:.2f},{:.2f}) half ({:.1f},{:.1f},{:.1f})", a_ref->GetFormID(),
					a_box.c.x, a_box.c.y, a_box.c.z, a_ref->GetAngle().x, a_ref->GetAngle().y, a_ref->GetAngle().z, a_box.h.x, a_box.h.y, a_box.h.z);
			}
			return true;
		}

		// Where sight reads a hazard along a ray (eye o, unit d) whose scene hit is at t (hazards.seen)
		bool SeesHazard(const RE::NiPoint3& a_o, const RE::NiPoint3& a_d, float a_t)
		{
			for (const auto& b : g_seenBoxes) {
				const RE::NiPoint3 q = a_o - b.c;
				float              o[3], d[3];
				for (int j = 0; j < 3; ++j) {
					o[j] = q.x * b.m[0][j] + q.y * b.m[1][j] + q.z * b.m[2][j];
					d[j] = a_d.x * b.m[0][j] + a_d.y * b.m[1][j] + a_d.z * b.m[2][j];
				}
				const float h[3]{ b.h.x, b.h.y, b.h.z };
				float       tn = -1e30f, tf = 1e30f;
				for (int j = 0; j < 3; ++j) {
					const float dj = std::abs(d[j]) < 1e-9f ? 1e-9f : d[j];
					float       t1 = (-h[j] - o[j]) / dj, t2 = (h[j] - o[j]) / dj;
					if (t1 > t2) {
						std::swap(t1, t2);
					}
					tn = (std::max)(tn, t1);
					tf = (std::min)(tf, t2);
				}
				if (tf > (std::max)(tn, 0.0f) && tn < a_t && (tn > 0 || a_t <= tf)) {
					return true;
				}
			}
			return false;
		}

		// -- hearing: every playing sound, seen from the sound system's own per-sound update (its thread)
		struct Heard
		{
			RE::NiPoint3                  pos;
			float                         volume;
			const RE::BSISoundCategory*   category;
			std::uint64_t                 at;
		};
		std::mutex                                     g_soundLock;
		std::unordered_map<const void*, Heard>         g_sounds;
		std::atomic<std::uint64_t>                     g_soundCalls{ 0 };
		using UpdateFn = bool (*)(RE::BSGameSound*);
		UpdateFn      g_update = nullptr;
		bool          g_hooked = false, g_polling = false;
		std::uint64_t g_hookedAt = 0;

		void Note(RE::BSGameSound* a_sound)
		{
			const bool live = a_sound->IsPlaying() && a_sound->QPositionSet() && !a_sound->IsMusic();
			std::scoped_lock l(g_soundLock);
			if (!live) {
				g_sounds.erase(a_sound);
				return;
			}
			RE::NiPoint3 p;
			a_sound->GetEmitterPositionImpl(p);
			g_sounds[a_sound] = { p, a_sound->volume, a_sound->category, NowMs() };
		}

		bool UpdateThunk(RE::BSGameSound* a_sound)
		{
			const bool r = g_update(a_sound);
			++g_soundCalls;
			__try {
				Note(a_sound);
			} __except (EXCEPTION_EXECUTE_HANDLER) {
			}
			return r;
		}

		bool InModule(const void* a_p)
		{
			MEMORY_BASIC_INFORMATION mbi{};
			return a_p && VirtualQuery(a_p, &mbi, sizeof(mbi)) && mbi.AllocationBase == GetModuleHandleW(nullptr);
		}

		// One live sound's vtable (BSXAudio2GameSound): read from the manager's table once, guarded (another thread owns it).
		std::uintptr_t* SoundVtable()
		{
			__try {
				auto* m = RE::BSAudioManager::GetSingleton();
				if (!m) {
					return nullptr;
				}
				for (auto it = m->activeSounds.begin(); it != m->activeSounds.end(); ++it) {
					if (auto* s = it->second) {
						auto* vt = *reinterpret_cast<std::uintptr_t**>(s);
						if (InModule(vt) && InModule(reinterpret_cast<void*>(vt[0x0E]))) {
							return vt;
						}
					}
				}
			} __except (EXCEPTION_EXECUTE_HANDLER) {
			}
			return nullptr;
		}

		void HookSounds()
		{
			if (g_hooked) {
				return;
			}
			auto* vt = SoundVtable();
			if (!vt) {
				return;
			}
			g_update = reinterpret_cast<UpdateFn>(vt[0x0E]);
			DWORD old = 0;
			if (VirtualProtect(&vt[0x0E], sizeof(std::uintptr_t), PAGE_EXECUTE_READWRITE, &old)) {
				vt[0x0E] = reinterpret_cast<std::uintptr_t>(&UpdateThunk);
				VirtualProtect(&vt[0x0E], sizeof(std::uintptr_t), old, &old);
				g_hooked = true;
				g_hookedAt = NowMs();
				logger::info("senses: hearing hooked (the sound update, vtable at {:X})", reinterpret_cast<std::uintptr_t>(vt));
			}
		}

		// Fallback when the update hook never runs: the manager's table, read guarded from this thread.
		void PollSounds()
		{
			__try {
				auto* m = RE::BSAudioManager::GetSingleton();
				for (auto it = m->activeSounds.begin(); it != m->activeSounds.end(); ++it) {
					if (it->second) {
						Note(it->second);
					}
				}
			} __except (EXCEPTION_EXECUTE_HANDLER) {
			}
		}

		// Sound categories by their names up the parent chain ("Voice", "Footsteps", "Music"...), learned once each.
		std::unordered_map<const RE::BSISoundCategory*, int> g_catKind;
		int CategoryKind(const RE::BSISoundCategory* a_cat)
		{
			if (auto it = g_catKind.find(a_cat); it != g_catKind.end()) {
				return it->second;
			}
			if (g_catKind.empty()) {
				if (auto* dh = RE::TESDataHandler::GetSingleton()) {
					for (auto* c : dh->GetFormArray<RE::BGSSoundCategory>()) {
						std::string chain;
						int         kind = -2;  // -2: by what's near it
						for (auto* p = c; p; p = p->parentCategory) {
							const std::string n = p->GetFullName() ? p->GetFullName() : "";
							chain += (chain.empty() ? "" : " < ") + std::format("{}({:08X})", n, p->GetFormID());
							// (the names are editor ids: $Voice, AudioCategoryVOC, NPC Footsteps, $Footsteps, $Music, AudioCategoryUI...)
							if (kind != -2) {
								continue;
							}
							if (n == "$Voice" || n.starts_with("AudioCategoryVOC")) {
								kind = 0;
							} else if (n.find("Footstep") != std::string::npos || n.starts_with("AudioCategoryFST")) {
								kind = 2;
							} else if (n == "$Music" || n.starts_with("AudioCategoryMUS") || n == "$UI" || n.starts_with("AudioCategoryUI")) {
								kind = -1;
							}
						}
						g_catKind[static_cast<const RE::BSISoundCategory*>(c)] = kind;
						logger::info("senses: sound category {} -> {}", chain, kind);
					}
				}
				if (auto it = g_catKind.find(a_cat); it != g_catKind.end()) {
					return it->second;
				}
			}
			g_catKind[a_cat] = -2;
			return -2;
		}

		// -- the frame
		void Begin(RE::PlayerCharacter* a_player)  // this write's pose and people
		{
			g_head = Header{};
			const auto feet = a_player->GetPosition();
			float      bodyYaw = a_player->GetAngleZ(), headYaw = bodyYaw, pitch = -a_player->GetAngleX();
			if (REL::Module::IsVR()) {
				if (auto* vr = a_player->GetVRNodeData(); vr && vr->HmdNode) {
					auto f = vr->HmdNode->world.rotate * RE::NiPoint3{ 0.0f, 1.0f, 0.0f };
					const float len = f.Length();
					if (len > 1e-3f && std::abs(f.x) + std::abs(f.y) > 1e-3f) {
						f = f / len;
						bodyYaw = headYaw = std::atan2(f.x, f.y);
						pitch = std::asin(std::clamp(f.z, -1.0f, 1.0f));
					}
				}
			}
			g_head.feet[0] = feet.x;
			g_head.feet[1] = feet.y;
			g_head.feet[2] = feet.z;
			g_head.bodyYaw = bodyYaw;
			g_head.headYaw = headYaw;
			g_head.pitch = pitch;
			// people (and the nearest 8 within 3000, drawn into sight as the sim draws them: cylinders r 25, 128 tall)
			g_people.clear();
			std::vector<std::pair<float, std::pair<RE::NiPoint3, std::uint8_t>>> nearby;
			for (const auto& h : RE::ProcessLists::GetSingleton()->highActorHandles) {
				auto a = h.get();
				if (!a || a.get() == a_player || !a->Is3DLoaded() || a->IsDisabled()) {
					continue;
				}
				const auto  p = a->GetPosition();
				const float d = p.GetDistance(feet);
				if (!shieldkin::puppet::ListActor(d, gates::Get().flyerSight, npcs::ServerFlies(npcs::ListId(a.get())), true)) {  // (round 307, FlyerSight; loaded: tested above)
					continue;
				}
				const float hmax = a->GetActorValueMax(RE::ActorValue::kHealth);
				const float hp = hmax > 0 ? a->AsActorValueOwner()->GetActorValue(RE::ActorValue::kHealth) / hmax : 1.0f;
				// (a foe the server fights us with is hostile and fighting here whatever its puppet's engine says: fights::InGroup)
				const bool  served = fights::InGroup(a->GetFormID());
				// (TownCalm) and a townsperson only this engine calls hostile is not: the party's word (statepipe::PartyFoe), not this game's
				const bool  hostile = served || statepipe::PartyFoe(a.get());
				g_people.push_back({ a->GetFormID(), { p.x, p.y, p.z }, std::clamp(hp, 0.0f, 1.0f), static_cast<std::uint8_t>(hostile),
					static_cast<std::uint8_t>(a->IsInCombat() || served), static_cast<std::uint8_t>(IsGuide(a.get())), static_cast<std::uint8_t>(a->IsDead()) });
				nearby.push_back({ d, { p, static_cast<std::uint8_t>(IsGuide(a.get()) ? 5 : hostile ? 4 : 3) } });
			}
			std::sort(nearby.begin(), nearby.end(), [](auto& a, auto& b) { return a.first < b.first; });
			g_near.clear();
			for (std::size_t i = 0; i < nearby.size() && i < 8; ++i) {
				if (nearby[i].first < 3000.0f) {
					g_near.push_back(nearby[i].second);
				}
			}
		}

		void StartImage()  // a new image from this write's pose, people and hazards
		{
			const RE::NiPoint3 feet{ g_head.feet[0], g_head.feet[1], g_head.feet[2] };
			g_eye = feet + RE::NiPoint3{ 0.0f, 0.0f, kEye };
			g_cy = std::cos(g_head.headYaw), g_sy = std::sin(g_head.headYaw), g_cp = std::cos(g_head.pitch), g_sp = std::sin(g_head.pitch);
			g_axis = { g_sy * g_cp, g_cy * g_cp, g_sp };
			g_seen = g_near;
			std::vector<std::pair<float, Box>> bs;
			for (const auto& b : g_boxes) {
				bs.push_back({ b.c.GetDistance(feet), b });
			}
			std::sort(bs.begin(), bs.end(), [](auto& a, auto& b) { return a.first < b.first; });
			g_seenBoxes.clear();
			for (std::size_t i = 0; i < bs.size() && i < kHazards; ++i) {
				if (bs[i].first < kNear) {
					g_seenBoxes.push_back(bs[i].second);
				}
			}
			g_workT = NowMs();
			g_workUs = 0;
			g_workDone = false;
			g_row = 0;
			g_lastStart = g_ticks;
		}

		void SightRows(RE::PlayerCharacter* a_player, RE::bhkWorld* a_world, int a_from, int a_to)
		{
			const std::uint32_t filter = Filter(a_player, RE::COL_LAYER::kLOS);
			const float         fx = 1.0f, fy = fx * kH / kW;  // tan(45 degrees); rows keep square pixels
			RE::BSReadLockGuard lock(a_world->worldLock);
			for (int r = a_from; r < a_to; ++r) {
				const float v = 1.0f - (r + 0.5f) / kH * 2.0f;
				for (int c = 0; c < kW; ++c) {
					const float u = (c + 0.5f) / kW * 2.0f - 1.0f;
					// head frame (x right, y forward, z up), pitched about x, then turned clockwise by the yaw
					float       x = u * fx, y = 1.0f, z = v * fy;
					const float n = std::sqrt(x * x + y * y + z * z);
					x /= n, y /= n, z /= n;
					const float y1 = y * g_cp - z * g_sp, z1 = y * g_sp + z * g_cp;
					const RE::NiPoint3 d{ x * g_cy + y1 * g_sy, -x * g_sy + y1 * g_cy, z1 };
					auto        h = Cast(a_world, g_eye, d, kRange, filter, true);
					float       t = h.t;
					std::uint8_t lab = h.hit ? LabelOf(a_player, h.ref) : 0;
					for (const auto& [p, plab] : g_seen) {  // people in front of the scene
						const float ox = g_eye.x - p.x, oy = g_eye.y - p.y;
						const float A = d.x * d.x + d.y * d.y, B = 2 * (ox * d.x + oy * d.y), C = ox * ox + oy * oy - 25.0f * 25.0f;
						const float disc = B * B - 4 * A * C;
						if (disc <= 0 || A < 1e-6f) {
							continue;
						}
						const float th = (-B - std::sqrt(disc)) / (2 * A);
						const float zh = g_eye.z + th * d.z;
						if (th > 0 && zh >= p.z && zh <= p.z + 128.0f && th < t) {
							t = th, lab = plab;
						}
					}
					if (!g_seenBoxes.empty() && SeesHazard(g_eye, d, t)) {
						lab = 7;
					}
					const float depth = t >= kRange ? 1.0f : std::clamp(t * (d.x * g_axis.x + d.y * g_axis.y + d.z * g_axis.z) / kRange, 0.0f, 1.0f);
					g_depthWork[r * kW + c] = depth;
					g_labelWork[r * kW + c] = lab;
				}
			}
		}

		void Touch(RE::PlayerCharacter* a_player, RE::bhkWorld* a_world)
		{
			const std::uint32_t filter = Filter(a_player, RE::COL_LAYER::kCharController);
			const RE::NiPoint3  feet{ g_head.feet[0], g_head.feet[1], g_head.feet[2] };
			const float         s = std::sin(g_head.bodyYaw), c = std::cos(g_head.bodyYaw);
			RE::BSReadLockGuard lock(a_world->worldLock);
			for (int k = 0; k < 16; ++k) {
				const float        a = k * 2.0f * std::numbers::pi_v<float> / 16.0f;
				const float        bx = std::sin(a), by = std::cos(a);
				const RE::NiPoint3 d{ bx * c + by * s, -bx * s + by * c, 0.0f };
				g_head.touch[k] = Cast(a_world, feet + RE::NiPoint3{ 0, 0, 40.0f }, d, kTouch, filter, false).t / kTouch;
				g_head.touch[16 + k] = Cast(a_world, feet + RE::NiPoint3{ 0, 0, 100.0f }, d, kTouch, filter, false).t / kTouch;
			}
			const RE::NiPoint3 fwd{ s, c, 0.0f };
			const float        tf = Cast(a_world, feet + RE::NiPoint3{ 0, 0, 100.0f }, fwd, 200.0f, filter, false).t;
			const float        ahead[6]{ 0, 25, 50, 100, 150, 200 };
			for (int i = 0; i < 6; ++i) {
				const float tdn = Cast(a_world, feet + fwd * ahead[i] + RE::NiPoint3{ 0, 0, 100.0f }, { 0, 0, -1.0f }, 400.0f, filter, false).t;
				float       rel = tdn >= 400.0f ? -1.0f : std::clamp((100.0f - tdn) / 300.0f, -1.0f, 1.0f);
				if (ahead[i] > tf + 1.0f) {
					rel = 1.0f;  // beyond a wall: the down ray would read the wall
				}
				g_head.touch[32 + i] = rel;
				if (i == 0) {
					g_head.below = 100.0f - tdn;
				}
			}
		}

		void Finish(RE::PlayerCharacter* a_player)
		{
			auto* av = a_player->AsActorValueOwner();
			const float hmax = a_player->GetActorValueMax(RE::ActorValue::kHealth), smax = a_player->GetActorValueMax(RE::ActorValue::kStamina);
			g_head.grounded = !a_player->IsInMidair();
			g_head.weapon = a_player->AsActorState()->IsWeaponDrawn();
			g_head.sneaking = a_player->IsSneaking();
			g_head.health = hmax > 0 ? std::clamp(av->GetActorValue(RE::ActorValue::kHealth) / hmax, 0.0f, 1.0f) : 1.0f;
			g_head.stamina = smax > 0 ? std::clamp(av->GetActorValue(RE::ActorValue::kStamina) / smax, 0.0f, 1.0f) : 1.0f;
			const RE::NiPoint3 feet{ g_head.feet[0], g_head.feet[1], g_head.feet[2] };
			// things to use (and the fires, for hearing)
			std::vector<std::pair<float, Thing>> things;
			std::vector<RE::NiPoint3>            fires;
			g_boxes.clear();
			RE::TES::GetSingleton()->ForEachReferenceInRange(a_player, kNear, [&](RE::TESObjectREFR* r) {
				if (!r || r->IsDisabled() || r->IsDeleted() || r->As<RE::Actor>()) {
					return RE::BSContainer::ForEachResult::kContinue;
				}
				if (Box b; HazardBox(r, b)) {  // (sounds near any hazard are fire's; the boxes go into sight)
					fires.push_back(b.c);
					g_boxes.push_back(b);
				}
				const int kind = KindOf(r);
				if (kind >= 0) {
					const auto p = r->GetPosition();
					things.push_back({ p.GetDistance(feet), { r->GetFormID(), { p.x, p.y, p.z }, static_cast<std::uint8_t>(kind), {} } });
				}
				return RE::BSContainer::ForEachResult::kContinue;
			});
			std::sort(things.begin(), things.end(), [](auto& a, auto& b) { return a.first < b.first; });
			if (things.size() > 32) {
				things.resize(32);
			}
			// sounds playing now, each with its kind: by its category's name, else by what it's at
			if (g_hooked && !g_polling && g_soundCalls == 0 && NowMs() - g_hookedAt > 5000) {
				g_polling = true;
				logger::info("senses: the sound update hook never ran; reading the sound table instead");
			}
			if (!g_hooked || g_polling) {
				PollSounds();
			}
			std::vector<Heard> heard;
			{
				std::scoped_lock l(g_soundLock);
				const auto       now = NowMs();
				for (auto it = g_sounds.begin(); it != g_sounds.end();) {
					if (now - it->second.at > 500) {
						it = g_sounds.erase(it);
					} else {
						heard.push_back(it->second);
						++it;
					}
				}
			}
			std::vector<Sound> sounds;
			for (const auto& h : heard) {
				int kind = CategoryKind(h.category);
				if (kind == -1) {
					continue;
				}
				if (kind == -2) {
					kind = 5;
					float best = 300.0f;
					for (const auto& hnd : RE::ProcessLists::GetSingleton()->highActorHandles) {
						auto a = hnd.get();
						if (!a || a.get() == a_player) {
							continue;
						}
						const float d = a->GetPosition().GetDistance(h.pos);
						if (d < best) {
							best = d;
							kind = a->IsDragon() ? 3 : a->IsInCombat() ? 1 : 5;
						}
					}
					if (kind == 5) {
						for (const auto& f : fires) {
							if (f.GetDistance(h.pos) < 400.0f) {
								kind = 4;
								break;
							}
						}
					}
				}
				sounds.push_back({ { h.pos.x, h.pos.y, h.pos.z }, h.volume, static_cast<std::uint8_t>(kind), {} });
				if (sounds.size() >= 64) {
					break;
				}
			}
			g_head.t = NowMs();
			g_head.frame = ++g_frames;
			g_head.castUs = static_cast<std::uint32_t>(g_castUs);
			g_head.sightFrame = g_sightFrames;
			g_head.sightAgeMs = static_cast<std::uint32_t>(g_head.t > g_sightT ? g_head.t - g_sightT : 0);
			g_head.nPeople = static_cast<std::uint16_t>(g_people.size());
			g_head.nThings = static_cast<std::uint16_t>(things.size());
			g_head.nSounds = static_cast<std::uint16_t>(sounds.size());
			const std::string tmp = g_path + ".tmp";
			{
				std::ofstream out(tmp, std::ios::binary | std::ios::trunc);
				out.write(reinterpret_cast<const char*>(&g_head), sizeof(g_head));
				out.write(reinterpret_cast<const char*>(g_depth), sizeof(g_depth));
				out.write(reinterpret_cast<const char*>(g_label), sizeof(g_label));
				out.write(reinterpret_cast<const char*>(g_people.data()), g_people.size() * sizeof(Person));
				for (const auto& [d, t] : things) {
					out.write(reinterpret_cast<const char*>(&t), sizeof(t));
				}
				out.write(reinterpret_cast<const char*>(sounds.data()), sounds.size() * sizeof(Sound));
			}
			std::error_code ec;
			std::filesystem::rename(tmp, g_path, ec);
			if (g_frames == 1 || g_frames % 1080 == 0) {
				logger::info("senses: frame {}, image {} ({} us of rays an image, {} ms old; {} people, {} things, {} sounds, {} hazards, {} sound updates seen)",
					g_frames, g_sightFrames, g_castUs, g_head.sightAgeMs, g_people.size(), things.size(), sounds.size(), g_boxes.size(), g_soundCalls.load());
			}
		}
	}

	void Start()
	{
		const char* name = std::getenv("SHIELDKIN_NAME");
		g_on = (name && *name) || GetPrivateProfileIntA("Test", "Senses", GetPrivateProfileIntA("Test", "Eyes", 0, "Data/SKSE/Plugins/ShieldKin.ini"), "Data/SKSE/Plugins/ShieldKin.ini") != 0;
		if (!g_on) {
			return;
		}
		g_path = name && *name ? std::format("Data/SKSE/Plugins/ShieldKin-senses-{}.bin", name) : "Data/SKSE/Plugins/ShieldKin-senses.bin";
		std::fill(std::begin(g_depth), std::end(g_depth), 1.0f);  // (nothing seen until the first image)
		std::fill(std::begin(g_label), std::end(g_label), std::uint8_t{ 0 });
		logger::info("senses: the bot's senses go to {}", g_path);
	}

	void Update(float a_delta)
	{
		if (!g_on) {
			return;
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* cell = player ? player->GetParentCell() : nullptr;
		auto* world = cell ? cell->GetbhkWorld() : nullptr;
		if (!player || !player->Is3DLoaded() || !world || RE::UI::GetSingleton()->GameIsPaused()) {
			g_row = -1;
			return;
		}
		HookSounds();
		g_clock += a_delta;
		try {
			// the image being cast: a slice of its rows this rendered frame
			if (g_row >= 0) {
				const auto t0 = std::chrono::steady_clock::now();
				const int  rows = std::clamp(static_cast<int>(std::ceil(kH * a_delta * kHz / (0.8f * kSightLag))), 2, kH);
				const int  to = (std::min)(kH, g_row + rows);
				SightRows(player, world, g_row, to);
				g_row = to;
				g_workUs += std::chrono::duration_cast<std::chrono::microseconds>(std::chrono::steady_clock::now() - t0).count();
				if (g_row >= kH) {
					g_row = -1;
					g_workDone = true;
				}
			}
			if (g_clock < 1.0f / kHz) {
				return;
			}
			g_clock = (std::min)(g_clock - 1.0f / kHz, 1.0f / kHz);
			// a write: the image cast since the last one (if done), this moment's body, touch, people, things, sounds
			if (g_workDone) {
				std::copy(std::begin(g_depthWork), std::end(g_depthWork), std::begin(g_depth));
				std::copy(std::begin(g_labelWork), std::end(g_labelWork), std::begin(g_label));
				g_sightT = g_workT;
				g_castUs = g_workUs;
				++g_sightFrames;
				g_workDone = false;
			}
			Begin(player);
			Touch(player, world);
			Finish(player);
			if (g_row < 0 && !g_workDone && (g_sightFrames == 0 || g_ticks - g_lastStart >= kSightEvery)) {
				StartImage();
			}
			++g_ticks;
		} catch (...) {
			g_row = -1;
		}
	}
}
