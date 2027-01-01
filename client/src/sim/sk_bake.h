// The plugin's calls for baking the world's cells from the player's own game install (server-rs/sk-sim/src/bakeffi.rs).
// The mod never ships the cells: the server names them (the `cells` message, a digest per cell), the game builds each one here, and predicts in a space only
// when every cell it holds has the server's digest. One worker thread; nothing here blocks the game.
#pragma once
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum { SK_BAKE_UNKNOWN = 0, SK_BAKE_BUILDING = 1, SK_BAKE_READY = 2, SK_BAKE_UNBUILDABLE = 3 };

// Start the worker. data_dir: the game's Data folder. cache_dir: a folder of the mod's own (the plugin indexes in index/, the baked cells in bank2/).
// Returns 0 started, 1 already running, -1 bad arguments.
int32_t sk_bake_start(const char* data_dir, const char* cache_dir);

// Ask for a cell: "x-<world hex>-<x>_<y>" (an exterior cell, e.g. "x-0000003C-4_-19") or "i-<cell hex>" (an interior). Queues and returns; a cell already
// known (building, ready, unbuildable) is not queued again. The cells of its 2 x 2 block (or the interior) are built together. 0 queued or known, -1 not started or bad key.
int32_t sk_bake_request(const char* cell_key);

// SK_BAKE_UNKNOWN (never asked), SK_BAKE_BUILDING, SK_BAKE_READY (the cell's digest, the same number the server sends in `cells`, is written to *digest if not null),
// SK_BAKE_UNBUILDABLE (the install cannot give it: report "cell-unbuildable <key>" to the server and stay unpredicted in that space).
int32_t sk_bake_status(const char* cell_key, uint64_t* digest);

// Stop the worker (it finishes the site it is on) and forget every status.
void sk_bake_stop(void);

#ifdef __cplusplus
}
#endif
