/* na_plugin.h: native plugins for NieR:Automata Remaster's mods.
 *
 * A plugin is a 64-bit DLL in a mod's folder, named by "native" in its
 * mod.json. It runs only once the player has allowed it on the mod's page
 * in F2, and again only after they allow it once more if the file changes.
 *
 * Export these (only na_plugin_start is required):
 *
 *   int  na_plugin_start(const NaHost* host);  return 0 when started
 *   void na_plugin_frame(double dt);           every frame, on the thread that presents
 *   void na_plugin_stop(void);                 before the DLL is unloaded
 *
 * Keep na_plugin_frame quick: the frame waits for it. The host pointer and
 * everything in it stay valid until na_plugin_stop returns, and may be used
 * from any thread. All text is UTF-8, ended by a 0.
 */
#ifndef NA_PLUGIN_H
#define NA_PLUGIN_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define NA_PLUGIN_API 2

typedef struct NaHost {
    uint32_t api;  /* NA_PLUGIN_API or later */
    uint32_t size; /* sizeof(NaHost) as the remaster has it */
    void* host;    /* pass as the first argument to every function below */

    /* A line in na_bridge.log, under the mod's name. */
    void (*log)(void* host, const char* text);
    /* A notice at the top left of the screen, for `seconds`. */
    void (*notice)(void* host, const char* text, double seconds);
    /* A setting's value, by its name in na_bridge_settings.txt: written to
       `out` (at most `room` bytes, ended by a 0). Returns its length, or -1
       if there is no such setting. */
    int64_t (*setting)(void* host, const char* key, char* out, size_t room);
    /* Puts a value over a setting while the mod is on; never saved.
       Returns 1, or 0 if there is no such setting. */
    int32_t (*set_setting)(void* host, const char* key, const char* value);
    void (*clear_setting)(void* host, const char* key);
    /* Seconds since the game started, and frames. */
    double (*time)(void* host);
    uint64_t (*frame)(void* host);

    /* API 2: the game's world. Check `size` before using these: a host with
       API 1 doesn't have them.
       Paused, the game's world stands still (characters, enemies, effects
       of the world, physics) while it goes on being drawn, so the camera
       can still move: for a photo mode. The F1 and F2 menus pause it too. */
    /* 1 if this build of the game can be paused. */
    int32_t (*can_pause)(void* host);
    /* Asks for the world to stand still (1) or lets it go (0). It stands
       still while any mod asks; turning the mod off lets it go. */
    void (*pause)(void* host, int32_t on);
    /* 1 while the world stands still, for any reason. */
    int32_t (*paused)(void* host);
    /* The world's speed: 1 the game's own, 0.25 a quarter (at most 4);
       below 0, as the game goes. */
    void (*set_game_speed)(void* host, double speed);
    double (*game_speed)(void* host);
    /* While it stands still, moves it on by so many of the game's frames. */
    void (*step)(void* host, uint32_t frames);
} NaHost;

#ifdef __cplusplus
}
#endif

#endif
