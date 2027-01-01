#pragma once

// What a test player sees, for whoever plays it (tools/linux/player-ai.py): where it stands and looks, the quest
// markers on its compass, the people around it, the menus up and the lines it can say. Written a few times a
// second to Data/SKSE/Plugins/ShieldKin-eyes[-<name>].json ([Test] Eyes=1). It plays through the headset and
// controllers like a person (vr_rig.py); this is only what a person would see.
#include <cstdint>
#include <string>
#include <vector>

namespace shieldkin::eyes
{
	void Start();
	void InvokeMenu(const std::string& a_menu, const std::string& a_path, const std::vector<double>& a_args);  // dev: !gym invoke <menu> <path.method> [numbers]
	void CallMenu(const std::string& a_menu, const std::string& a_callback, const std::vector<double>& a_args, int a_flag = -1);  // dev: !gym call <menu> <callback> [numbers] [true|false]: that menu's own callback (GameDelegate.call); a_flag >= 0 appends a bool
	void ActivateLine(const std::string& a_menu, int a_index, int a_how);  // dev: !gym topic <n> (how 1: the movie's TopicClicked callback) / !gym press <n> [menu] (how 2: the list clip's onItemPress)
	void SelectLine(const std::string& a_menu, int a_index);  // dev: !gym select <n> [menu]: that menu's list highlight onto entry n (docs/design/interaction-gym.md)
	void SelectItem(const std::string& a_menu, std::uint32_t a_base);  // dev: !gym item <menu> <base hex>: the InventoryMenu's highlight onto that item's entry
}
