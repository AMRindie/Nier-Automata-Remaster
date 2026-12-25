-- Photo Mode: freezes the game's world and frees the camera.
--
-- Shipped with the remaster, but a mod like any other: everything here uses
-- the `remaster` API in mods/MODDING.md, so it is also an example of panels,
-- the camera, pausing, colour grading and photos.

local open_key = remaster.option{ id = "key", label = "Open with", choices = { "F3", "F4", "F5", "F6", "F7" }, default = "F3" }
local freeze_on_open = remaster.option{ id = "freeze", label = "Freeze the world when opened", default = true }
local look_mode = remaster.option{ id = "look", label = "Mouse look", choices = { "Hold right button", "Always" }, default = "Hold right button" }

remaster.on("option", function(id, value)
  if id == "key" then open_key = value
  elseif id == "freeze" then freeze_on_open = value
  elseif id == "look" then look_mode = value end
end)

local FILTERS = { "None", "Black & White", "Sepia", "Cinematic", "Noir", "Faded Film", "Vintage", "Cold", "Warm", "Bleach Bypass", "Cross Process", "YoRHa" }
local LETTERBOX = { "Off", "1.85 : 1", "2.39 : 1", "2.76 : 1", "4 : 3", "1 : 1" }
local LETTERBOX_RATIO = { ["Off"] = 0, ["1.85 : 1"] = 1.85, ["2.39 : 1"] = 2.39, ["2.76 : 1"] = 2.76, ["4 : 3"] = 4 / 3, ["1 : 1"] = 1 }
local PAGES = { "Camera", "Image", "Effects" }

-- Each page's settings as they start, and as its reset puts them back.
local function image_defaults()
  return { brightness = 0, contrast = 1, saturation = 1, temperature = 0, tint = 0, filter = "None", strength = 1 }
end
local function effects_defaults()
  return { vignette = 0, grain = 0, sharpen = 0, chromatic = 0, letterbox = "Off", fog = 1, fog_distance = 1, shafts = 1 }
end
local function neutral_look()
  local look = image_defaults()
  for k, v in pairs(effects_defaults()) do look[k] = v end
  return look
end
local CAMERA_DEFAULTS = { speed = 4, sensitivity = 0.12, game_speed = 1 }

local state = {
  open = false,
  frozen = true,
  panels = true,
  page = "Camera",
  speed = 4,          -- metres a second
  sensitivity = 0.12, -- degrees a mouse count
  game_speed = 1,
}
local look = neutral_look()
local pose, start_pose

-- A key's press, not its being held.
local held = {}
local function pressed(key)
  local down = remaster.key_down(key)
  local was = held[key]
  held[key] = down
  return down and not was
end

local function clamp(v, lo, hi) return math.max(lo, math.min(hi, v)) end
local function copy(t) local c = {} for k, v in pairs(t) do c[k] = v end return c end

-- The look: a color grade on the picture, and three of the remaster's own
-- settings (fog density and distance, light shafts) put over the player's
-- while open.
local function apply_look()
  remaster.set_grade{
    brightness = look.brightness, contrast = look.contrast, saturation = look.saturation,
    temperature = look.temperature, tint = look.tint,
    filter = look.filter, strength = look.strength,
    vignette = look.vignette, grain = look.grain, sharpen = look.sharpen, chromatic = look.chromatic,
    letterbox = LETTERBOX_RATIO[look.letterbox] or 0,
  }
  remaster.set_setting("fog_density", look.fog)
  remaster.set_setting("fog_distance", look.fog_distance)
  remaster.set_setting("light_shafts", look.shafts)
end

local function clear_look()
  remaster.clear_grade()
  remaster.clear_setting("fog_density")
  remaster.clear_setting("fog_distance")
  remaster.clear_setting("light_shafts")
end

local function world()
  remaster.pause(state.frozen)
  remaster.set_game_speed(state.game_speed)
end

local function page_items()
  if state.page == "Camera" then
    return {
      { heading = "CAMERA" },
      { slider = "fov", label = "FIELD OF VIEW", min = 10, max = 120, step = 1, value = pose.fov, unit = "°" },
      { slider = "roll", label = "ROLL", min = -90, max = 90, step = 1, value = pose.roll, unit = "°" },
      { slider = "speed", label = "MOVE SPEED", min = 0.5, max = 30, step = 0.5, value = state.speed, unit = " M/S" },
      { slider = "sensitivity", label = "LOOK SPEED", min = 0.02, max = 0.5, step = 0.01, value = state.sensitivity },
      { heading = "TIME" },
      { toggle = "frozen", label = "FREEZE", value = state.frozen },
      { slider = "game_speed", label = "GAME SPEED", min = 0.05, max = 1, step = 0.05, value = state.game_speed, enabled = not state.frozen },
      { button = "step", label = "NEXT FRAME", enabled = state.frozen },
    }
  elseif state.page == "Image" then
    return {
      { heading = "COLOR" },
      { slider = "brightness", label = "EXPOSURE", min = -3, max = 3, step = 0.1, value = look.brightness, unit = " EV" },
      { slider = "contrast", label = "CONTRAST", min = 0.5, max = 1.8, step = 0.05, value = look.contrast },
      { slider = "saturation", label = "SATURATION", min = 0, max = 2, step = 0.05, value = look.saturation },
      { slider = "temperature", label = "TEMPERATURE", min = -1, max = 1, step = 0.05, value = look.temperature },
      { slider = "tint", label = "TINT", min = -1, max = 1, step = 0.05, value = look.tint },
      { heading = "FILTER" },
      { choice = "filter", label = "FILTER", choices = FILTERS, value = look.filter },
      { slider = "strength", label = "STRENGTH", min = 0, max = 1, step = 0.05, value = look.strength, enabled = look.filter ~= "None" },
    }
  else
    return {
      { heading = "LENS" },
      { slider = "vignette", label = "VIGNETTE", min = 0, max = 1, step = 0.05, value = look.vignette },
      { slider = "grain", label = "FILM GRAIN", min = 0, max = 1, step = 0.05, value = look.grain },
      { slider = "sharpen", label = "SHARPEN", min = 0, max = 1, step = 0.05, value = look.sharpen },
      { slider = "chromatic", label = "CHROMATIC ABERRATION", min = 0, max = 1, step = 0.05, value = look.chromatic },
      { choice = "letterbox", label = "LETTERBOX", choices = LETTERBOX, value = look.letterbox },
      { heading = "AIR" },
      { slider = "fog", label = "FOG DENSITY", min = 0, max = 4, step = 0.1, value = look.fog },
      { slider = "fog_distance", label = "FOG DISTANCE", min = 0.25, max = 4, step = 0.05, value = look.fog_distance },
      { slider = "shafts", label = "LIGHT SHAFTS", min = 0, max = 2, step = 0.1, value = look.shafts },
    }
  end
end

local function show()
  if not state.panels then
    remaster.close_panel("settings")
    remaster.close_panel("controls")
    return
  end
  local items = { { choice = "page", label = "PAGE", choices = PAGES, value = state.page } }
  for _, item in ipairs(page_items()) do table.insert(items, item) end
  table.insert(items, { space = 6 })
  table.insert(items, { button = "reset_page", label = "RESET PAGE SETTINGS" })
  table.insert(items, { button = "reset_all", label = "RESET ALL SETTINGS" })
  table.insert(items, { button = "photo", label = "TAKE PHOTO" })
  remaster.panel{ id = "settings", anchor = "bottom_left", x = 24, y = 132, width = 520, title = "PHOTO MODE", items = items }
  remaster.panel{
    id = "controls", anchor = "bottom", x = 0, y = 24, width = 1180, dark = true,
    items = {
      { keys = { { "W A S D", "MOVE" }, { "Q  E", "DOWN / UP" }, { "RIGHT MOUSE", "LOOK" }, { "WHEEL", "ZOOM" }, { "Z  C", "ROLL" } } },
      { keys = { { ">", "NEXT FRAME" }, { "L", state.frozen and "UNFREEZE" or "FREEZE" }, { "P", "PHOTO" }, { "H", "HIDE PANELS" }, { "R", "RESET CAMERA" }, { "↑ ↓ ← →  ENTER", "SETTINGS" }, { open_key, "EXIT" } } },
    },
  }
  remaster.focus("settings")
end

local function open()
  local camera = remaster.camera()
  if not camera then
    remaster.notice("PHOTO MODE: NO CAMERA YET", 3)
    return
  end
  state.open = true
  state.frozen = freeze_on_open and remaster.can_pause()
  state.panels = true
  pose = camera
  start_pose = copy(camera)
  remaster.capture_input(true)
  remaster.hide_hud(true)
  world()
  apply_look()
  show()
end

local function close()
  state.open = false
  remaster.close_panel("settings")
  remaster.close_panel("controls")
  remaster.capture_input(false)
  remaster.release_camera()
  remaster.hide_hud(false)
  remaster.pause(false)
  remaster.set_game_speed(nil)
  clear_look()
end

local function step()
  if state.frozen then remaster.step(1) end
end

local function set_frozen(on)
  state.frozen = on and remaster.can_pause()
  world()
  show()
end

local function photo()
  remaster.take_photo()
  remaster.notice("PHOTO SAVED IN THE GAME'S PHOTOS FOLDER", 2)
end

-- Each page put back as it started: the camera page keeps where the
-- camera is, but not how it is set.
local function reset_camera_page()
  pose.fov, pose.roll = start_pose.fov, 0
  state.speed, state.sensitivity, state.game_speed = CAMERA_DEFAULTS.speed, CAMERA_DEFAULTS.sensitivity, CAMERA_DEFAULTS.game_speed
  state.frozen = remaster.can_pause()
  world()
end

local function reset_page(page)
  if page == "Camera" then reset_camera_page()
  else
    local defaults = page == "Image" and image_defaults() or effects_defaults()
    for k, v in pairs(defaults) do look[k] = v end
    apply_look()
  end
end

-- What each slider and choice of the look sets.
local LOOK_KEYS = {
  brightness = true, contrast = true, saturation = true, temperature = true, tint = true,
  filter = true, strength = true, vignette = true, grain = true, sharpen = true, chromatic = true,
  letterbox = true, fog = true, fog_distance = true, shafts = true,
}

remaster.on("ui", function(panel, id, value)
  if id == "page" then state.page = value; show()
  elseif id == "fov" then pose.fov = value
  elseif id == "roll" then pose.roll = value
  elseif id == "speed" then state.speed = value
  elseif id == "sensitivity" then state.sensitivity = value
  elseif id == "frozen" then set_frozen(value)
  elseif id == "game_speed" then state.game_speed = value; world()
  elseif id == "step" then step()
  elseif id == "reset_page" then reset_page(state.page); show()
  elseif id == "reset_all" then
    for _, page in ipairs(PAGES) do reset_page(page) end
    show()
  elseif LOOK_KEYS[id] then
    look[id] = value
    apply_look()
    -- (The strength slider is greyed out without a filter.)
    if id == "filter" then show() end
  elseif id == "photo" then photo()
  end
end)

remaster.on("frame", function(dt)
  if pressed(open_key) then
    if state.open then close() else open() end
    return
  end
  if not state.open then return end

  if pressed("L") then set_frozen(not state.frozen) end
  if pressed(".") then step() end
  if pressed("P") then photo() end
  if pressed("H") then state.panels = not state.panels; show() end
  if pressed("R") then pose = copy(start_pose); show() end
  if pressed("ESCAPE") then close(); return end

  -- Looking: the mouse while its right button is held (or always), but
  -- not while the pointer is on a panel: the mouse is the panel's there.
  local mouse = remaster.mouse()
  if (look_mode == "Always" or mouse.right) and not mouse.on_panel then
    pose.yaw = pose.yaw - mouse.dx * state.sensitivity
    pose.pitch = clamp(pose.pitch - mouse.dy * state.sensitivity, -89, 89)
  end
  local changed = false
  if mouse.wheel ~= 0 then
    pose.fov = clamp(pose.fov - mouse.wheel * 3, 10, 120)
    changed = true
  end
  local roll_by = (remaster.key_down("C") and 1 or 0) - (remaster.key_down("Z") and 1 or 0)
  if roll_by ~= 0 then
    pose.roll = clamp(pose.roll + roll_by * 45 * dt, -90, 90)
    changed = true
  end

  -- Moving, along where the camera looks.
  local yaw, pitch = math.rad(pose.yaw), math.rad(pose.pitch)
  local ahead = { math.sin(yaw) * math.cos(pitch), math.sin(pitch), math.cos(yaw) * math.cos(pitch) }
  local right = { -math.cos(yaw), 0, math.sin(yaw) }
  local f = (remaster.key_down("W") and 1 or 0) - (remaster.key_down("S") and 1 or 0)
  local r = (remaster.key_down("D") and 1 or 0) - (remaster.key_down("A") and 1 or 0)
  local u = (remaster.key_down("E") and 1 or 0) - (remaster.key_down("Q") and 1 or 0)
  local speed = state.speed
  if remaster.key_down("SHIFT") then speed = speed * 4 end
  if remaster.key_down("CTRL") then speed = speed * 0.25 end
  local by = speed * math.min(dt, 0.1)
  pose.x = pose.x + (ahead[1] * f + right[1] * r) * by
  pose.y = pose.y + (ahead[2] * f + u) * by
  pose.z = pose.z + (ahead[3] * f + right[3] * r) * by

  remaster.set_camera(pose)
  -- (The camera page's sliders follow the wheel and the roll keys.)
  if changed and state.page == "Camera" then show() end
end)

remaster.on("stop", function()
  if state.open then close() end
end)
