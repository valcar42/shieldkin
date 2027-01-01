#include "BrawlFeel.h"

#include "Frame.h"

#include <chrono>
#include <cstdio>
#include <mutex>
#include <vector>

// FeelLog v1 writer. Records F (frame), B (body), S (state), M (marker) now; C (contact) and P (penetration) come with the
// contact listener (P0b). Same rules as Brawl.cpp: nothing kept across frames but handles, no references on engine Havok
// objects, main thread only, every actor validated in the frame it is read.

namespace shieldkin::brawl::feel
{
	namespace
	{
		constexpr auto  kIni = "Data/SKSE/Plugins/ShieldKin.ini";
		constexpr float kHavokToGame = 69.99125f;
		constexpr std::uint32_t kPlayerId = 0x14;

		struct Writer
		{
			std::FILE*               f{};
			std::vector<std::uint8_t> buf;
			std::chrono::steady_clock::time_point t0{};

			template <class T>
			void Put(const T& a_v)
			{
				const auto* p = reinterpret_cast<const std::uint8_t*>(&a_v);
				buf.insert(buf.end(), p, p + sizeof(T));
			}
			void PutStr(std::string_view a_s)
			{
				const auto n = static_cast<std::uint16_t>((std::min)(a_s.size(), std::size_t{ 65535 }));
				Put(n);
				buf.insert(buf.end(), a_s.begin(), a_s.begin() + n);
			}
			void Flush()
			{
				if (f && !buf.empty()) {
					std::fwrite(buf.data(), 1, buf.size(), f);
				}
				buf.clear();
			}
		};

		std::mutex               g_lock;  // commands may come from the console bridge's thread
		Writer                   g_w;
		std::vector<std::string> g_marks;
		std::vector<std::uint8_t> g_pending;  // C records waiting for their frame's F
		bool                     g_enabled = false, g_checked = false;
		float                    g_range = 400.0f;
		int                      g_maxActors = 4;

		void Quat(const RE::hkRotation& a_r, float a_q[4])
		{
			// hkMatrix3 is three columns; element (row r, col c) = col[c][r].
			float m[3][3];
			const RE::hkVector4* cols[3] = { &a_r.col0, &a_r.col1, &a_r.col2 };
			for (int c = 0; c < 3; ++c) {
				float v[4];
				_mm_storeu_ps(v, cols[c]->quad);
				for (int r = 0; r < 3; ++r) {
					m[r][c] = v[r];
				}
			}
			const float tr = m[0][0] + m[1][1] + m[2][2];
			if (tr > 0.0f) {
				const float s = std::sqrt(tr + 1.0f) * 2.0f;
				a_q[3] = 0.25f * s;
				a_q[0] = (m[2][1] - m[1][2]) / s;
				a_q[1] = (m[0][2] - m[2][0]) / s;
				a_q[2] = (m[1][0] - m[0][1]) / s;
			} else if (m[0][0] > m[1][1] && m[0][0] > m[2][2]) {
				const float s = std::sqrt(1.0f + m[0][0] - m[1][1] - m[2][2]) * 2.0f;
				a_q[3] = (m[2][1] - m[1][2]) / s;
				a_q[0] = 0.25f * s;
				a_q[1] = (m[0][1] + m[1][0]) / s;
				a_q[2] = (m[0][2] + m[2][0]) / s;
			} else if (m[1][1] > m[2][2]) {
				const float s = std::sqrt(1.0f + m[1][1] - m[0][0] - m[2][2]) * 2.0f;
				a_q[3] = (m[0][2] - m[2][0]) / s;
				a_q[0] = (m[0][1] + m[1][0]) / s;
				a_q[1] = 0.25f * s;
				a_q[2] = (m[1][2] + m[2][1]) / s;
			} else {
				const float s = std::sqrt(1.0f + m[2][2] - m[0][0] - m[1][1]) * 2.0f;
				a_q[3] = (m[1][0] - m[0][1]) / s;
				a_q[0] = (m[0][2] + m[2][0]) / s;
				a_q[1] = (m[1][2] + m[2][1]) / s;
				a_q[2] = 0.25f * s;
			}
		}

		void QuatNi(const RE::NiMatrix3& a_m, float a_q[4])
		{
			RE::hkRotation r;
			r.col0.quad = _mm_setr_ps(a_m.entry[0][0], a_m.entry[1][0], a_m.entry[2][0], 0.0f);
			r.col1.quad = _mm_setr_ps(a_m.entry[0][1], a_m.entry[1][1], a_m.entry[2][1], 0.0f);
			r.col2.quad = _mm_setr_ps(a_m.entry[0][2], a_m.entry[1][2], a_m.entry[2][2], 0.0f);
			Quat(r, a_q);
		}

		void Body(std::uint32_t a_actor, std::uint8_t a_index, std::uint8_t a_kind, const float a_pos[3], const float a_q[4], const float a_lin[3],
			const float a_ang[3])
		{
			g_w.Put(static_cast<std::uint8_t>('B'));
			g_w.Put(a_actor);
			g_w.Put(a_index);
			g_w.Put(a_kind);
			for (int k = 0; k < 3; ++k) g_w.Put(a_pos[k]);
			for (int k = 0; k < 4; ++k) g_w.Put(a_q[k]);
			for (int k = 0; k < 3; ++k) g_w.Put(a_lin[k]);
			for (int k = 0; k < 3; ++k) g_w.Put(a_ang[k]);
		}

		void Node(std::uint32_t a_actor, std::uint8_t a_index, std::uint8_t a_kind, const RE::NiAVObject* a_node)
		{
			if (!a_node) {
				return;
			}
			const float pos[3]{ a_node->world.translate.x, a_node->world.translate.y, a_node->world.translate.z };
			float       q[4];
			QuatNi(a_node->world.rotate, q);
			const float zero[3]{};
			Body(a_actor, a_index, a_kind, pos, q, zero, zero);  // (velocities from differences, in the scorer)
		}

		// One actor's ragdoll bodies (kind 0) and the animated bones they follow (kind 1). Validated in this frame.
		void LogActor(RE::Actor* a_actor, RE::bhkWorld* a_world)
		{
			if (!a_actor || a_actor->IsDeleted() || a_actor->IsDisabled() || !a_actor->Is3DLoaded()) {
				return;
			}
			auto* root = a_actor->Get3D();
			auto* cell = a_actor->GetParentCell();
			if (!root || !cell || !cell->IsAttached() || cell->GetbhkWorld() != a_world) {
				return;
			}
			const auto id = a_actor->GetFormID();
			Node(id, 0, 6, root);  // the actor's root (kind 6): launches show as its rise
			RE::BSTSmartPointer<RE::BSAnimationGraphManager> mgr;
			if (a_actor->GetAnimationGraphManager(mgr) && mgr) {
				const auto idx = mgr->GetRuntimeData().activeGraph;
				if (idx < mgr->graphs.size() && mgr->graphs[idx]) {
					auto* drv = mgr->graphs[idx]->characterInstance.ragdollDriver.get();
					auto* rd = drv ? drv->ragdoll : nullptr;
					const auto* skel = rd ? rd->skeleton.get() : nullptr;
					if (rd && skel) {
						const int nb = (std::min)(static_cast<int>(rd->rigidBodies.size()), 255);
						for (int b = 0; b < static_cast<int>(rd->boneToRigidBodyMap.size()) && b < static_cast<int>(skel->bones.size()); ++b) {
							const int i = rd->boneToRigidBodyMap[b];
							if (i < 0 || i >= nb || !rd->rigidBodies[i]) {
								continue;
							}
							const auto& mo = rd->rigidBodies[i]->motion;
							float       t[4], lin[4], ang[4], q[4];
							_mm_storeu_ps(t, mo.motionState.transform.translation.quad);
							_mm_storeu_ps(lin, mo.linearVelocity.quad);
							_mm_storeu_ps(ang, mo.angularVelocity.quad);
							Quat(mo.motionState.transform.rotation, q);
							const float pos[3]{ t[0] * kHavokToGame, t[1] * kHavokToGame, t[2] * kHavokToGame };
							const float lv[3]{ lin[0] * kHavokToGame, lin[1] * kHavokToGame, lin[2] * kHavokToGame };
							Body(id, static_cast<std::uint8_t>(i), 0, pos, q, lv, ang);
							if (const char* name = skel->bones[b].name.c_str(); name && *name) {
								Node(id, static_cast<std::uint8_t>(i), 1, root->GetObjectByName(name));
							}
						}
					}
				}
			}
			std::uint8_t life = 0, knock = 0;
			if (const auto* st = a_actor->AsActorState()) {
				life = static_cast<std::uint8_t>(st->GetLifeState());
				knock = static_cast<std::uint8_t>(st->GetKnockState());
			}
			bool staggered = false;
			a_actor->GetGraphVariableBool("IsStaggering", staggered);
			g_w.Put(static_cast<std::uint8_t>('S'));
			g_w.Put(id);
			g_w.Put(life);
			g_w.Put(knock);
			g_w.Put(static_cast<std::uint8_t>(staggered ? 1 : 0));
		}

		bool Enabled()
		{
			if (!g_checked) {
				g_checked = true;
				g_enabled = GetPrivateProfileIntA("BRAWL", "FeelLog", 0, kIni) != 0;
				char buf[32]{};
				GetPrivateProfileStringA("BRAWL", "FeelRange", "400", buf, sizeof(buf), kIni);
				g_range = static_cast<float>(std::atof(buf));
				g_maxActors = static_cast<int>(GetPrivateProfileIntA("BRAWL", "FeelActors", 4, kIni));
				if (g_enabled) {
					logger::info("brawl: feel logger on (range {}, {} actors)", g_range, g_maxActors);
				}
			}
			return g_enabled;
		}
	}

	void Update()
	{
		if (!Enabled()) {
			return;
		}
		std::scoped_lock l(g_lock);
		if (!g_w.f) {
			return;
		}
		auto* player = RE::PlayerCharacter::GetSingleton();
		auto* ui = RE::UI::GetSingleton();
		auto* cell = player ? player->GetParentCell() : nullptr;
		if (!cell || !player->Is3DLoaded() || (ui && ui->IsMenuOpen(RE::LoadingMenu::MENU_NAME))) {
			return;
		}
		auto* world = cell->GetbhkWorld();
		const double t = std::chrono::duration<double>(std::chrono::steady_clock::now() - g_w.t0).count();
		g_w.Put(static_cast<std::uint8_t>('F'));
		g_w.Put(t);
		g_w.Put(frame::Rate() > 0.0f ? 1000.0f / frame::Rate() : 0.0f);  // (the frame hook's 5 s mean; per-frame time comes with P0b)
		g_w.Put(0.0f);
		for (auto& m : g_marks) {
			g_w.Put(static_cast<std::uint8_t>('M'));
			g_w.PutStr(m);
		}
		g_marks.clear();
		g_w.buf.insert(g_w.buf.end(), g_pending.begin(), g_pending.end());
		g_pending.clear();
		if (auto* vr = player->GetVRNodeData()) {
			Node(kPlayerId, 0, 2, vr->LeftWandNode.get());
			Node(kPlayerId, 0, 3, vr->RightWandNode.get());
		}
		if (auto* lists = RE::ProcessLists::GetSingleton()) {
			const auto here = player->GetPosition();
			std::vector<std::pair<float, RE::ActorHandle>> nearby;
			for (auto& h : lists->highActorHandles) {
				auto a = h.get();
				if (a && !a->IsDeleted() && a->Is3DLoaded()) {
					const float d = a->GetPosition().GetDistance(here);
					if (d <= g_range) {
						nearby.emplace_back(d, h);
					}
				}
			}
			std::sort(nearby.begin(), nearby.end(), [](const auto& x, const auto& y) { return x.first < y.first; });
			for (int i = 0; i < static_cast<int>(nearby.size()) && i < g_maxActors; ++i) {
				auto a = nearby[static_cast<std::size_t>(i)].second.get();
				LogActor(a.get(), world);
			}
		}
		if (g_w.buf.size() > (1u << 20)) {
			g_w.Flush();
		}
	}

	void Contact(std::uint32_t a_actor, std::uint8_t a_index, std::uint8_t a_source, const RE::NiPoint3& a_point, const RE::NiPoint3& a_dir, float a_impulse)
	{
		std::scoped_lock l(g_lock);
		if (!g_enabled || !g_w.f) {
			return;
		}
		// Kept until this frame's F record is written (BRAWL's update runs before the logger's), so the contact lands in its frame.
		Writer tmp;
		tmp.Put(static_cast<std::uint8_t>('C'));
		tmp.Put(a_actor);
		tmp.Put(a_index);
		tmp.Put(a_source);
		for (float f : { a_point.x, a_point.y, a_point.z, a_dir.x, a_dir.y, a_dir.z, a_impulse }) {
			tmp.Put(f);
		}
		g_pending.insert(g_pending.end(), tmp.buf.begin(), tmp.buf.end());
	}

	bool Command(const std::string& a_cmd)
	{
		if (a_cmd.rfind("!feel", 0) != 0) {
			return false;
		}
		std::scoped_lock l(g_lock);
		auto say = [](const std::string& s) {
			logger::info("{}", s);
			if (auto* c = RE::ConsoleLog::GetSingleton()) {
				c->Print("%s", s.c_str());
			}
		};
		if (!Enabled()) {
			say("feel: off ([BRAWL] FeelLog=0)");
			return true;
		}
		std::istringstream in(a_cmd);
		std::string        verb, sub;
		in >> verb >> sub;
		if (sub == "start") {
			std::string scenario, layer;
			in >> scenario >> layer;
			if (g_w.f) {
				g_w.Flush();
				std::fclose(g_w.f);
			}
			const auto dir = SKSE::log::log_directory();
			const auto path = (dir ? *dir : std::filesystem::path(".")) / std::format("feel-{}-{}.bin", scenario, layer);
			g_w.f = _wfopen(path.c_str(), L"wb");
			g_w.t0 = std::chrono::steady_clock::now();
			g_w.buf.clear();
			g_marks.clear();
			if (!g_w.f) {
				say("feel: cannot open " + path.string());
				return true;
			}
			g_w.buf.insert(g_w.buf.end(), { 'S', 'K', 'F', 'L' });
			g_w.Put(std::uint32_t{ 1 });
			g_w.PutStr(scenario);
			g_w.PutStr(layer);
			say("feel: start " + path.string());
		} else if (sub == "mark") {
			std::string rest;
			std::getline(in, rest);
			if (!rest.empty() && rest[0] == ' ') {
				rest.erase(0, 1);
			}
			g_marks.push_back(rest);
		} else if (sub == "stop") {
			if (g_w.f) {
				g_w.Flush();
				std::fclose(g_w.f);
				g_w.f = nullptr;
			}
			say("feel: stop");
		}
		return true;
	}
}
