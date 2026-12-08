-- FavorOS Terminal configuration.
-- Follows the system theme and accent, uses a translucent glass window (the compositor shows
-- the desktop wallpaper — animated when live wallpaper is on — through it at no CPU cost),
-- a softly blinking cursor and a quiet tab bar. Nothing redraws while the terminal is idle.

local wezterm = require 'wezterm'
local act = wezterm.action
local config = wezterm.config_builder()

-- ============================================================================
-- 1. Live FavorOS System Settings Sync (dark_mode + accent preset)
-- ============================================================================
local function resolve_favor_root()
  local env_root = os.getenv('FAVOR_ROOT')
  if env_root and #env_root > 0 then
    return env_root
  end
  local f = io.open('/var/lib/favoros/system/favor-settings.toml', 'r')
  if f then
    f:close()
    return '/var/lib/favoros'
  end
  local home = os.getenv('HOME') or '/root'
  return home .. '/.local/share/favoros'
end

local function read_favor_settings()
  local dark_mode = true
  local accent = 'sky'
  local path = resolve_favor_root() .. '/system/favor-settings.toml'
  wezterm.add_to_config_reload_watch_list(path)
  local f = io.open(path, 'r')
  if f then
    for line in f:lines() do
      local k, v = line:match('^%s*([%w_]+)%s*=%s*(.-)%s*$')
      if k == 'dark_mode' then
        dark_mode = (v ~= 'false')
      elseif k == 'accent' then
        accent = v:gsub('"', ''):lower()
      end
    end
    f:close()
  end
  return dark_mode, accent
end

local ACCENTS = {
  ocean   = { main = '#38BDF8', soft = '#7DD3FC', glow = '#2589F5', alt = '#6366F1', dim = '#0C4A6E' },
  sky     = { main = '#38BDF8', soft = '#7DD3FC', glow = '#0EA5E9', alt = '#6366F1', dim = '#0C4A6E' },
  violet  = { main = '#A78BFA', soft = '#C4B5FD', glow = '#8B5CF6', alt = '#38BDF8', dim = '#4C1D95' },
  emerald = { main = '#34D399', soft = '#6EE7B7', glow = '#10B981', alt = '#38BDF8', dim = '#064E3B' },
  coral   = { main = '#FB7185', soft = '#FDA4AF', glow = '#F45C76', alt = '#A855F7', dim = '#881337' },
  rose    = { main = '#FB7185', soft = '#FDA4AF', glow = '#F43F5E', alt = '#A855F7', dim = '#881337' },
}

local is_dark, accent_key = read_favor_settings()
local ac = ACCENTS[accent_key] or ACCENTS.ocean

-- Locate Fish shell (standalone RootFS or staged dev fallback)
local function resolve_fish_prog()
  local candidates = {
    os.getenv('FAVOR_FISH_BIN') or '',
    '/usr/bin/fish',
    '/bin/fish',
    '/bin/sh',
  }
  for _, p in ipairs(candidates) do
    if #p > 0 then
      local fh = io.open(p, 'r')
      if fh then
        fh:close()
        if p:match('fish$') then
          return { p, '-l' }
        end
        return { p }
      end
    end
  end
  return { '/bin/sh' }
end

-- ============================================================================
-- 2. Rendering Engine & Smooth Animations (60 FPS, wl_shm Software on favor-dwm)
-- ============================================================================
config.front_end = 'Software'
config.enable_wayland = true
-- Easing animations (cursor blink, bell) at 30 FPS; scrolling may use up to 60.
config.animation_fps = 30
config.max_fps = 60
config.default_prog = resolve_fish_prog()
config.term = 'xterm-256color'
config.check_for_updates = false
config.automatically_reload_config = true
config.window_close_confirmation = 'NeverPrompt'

-- Smooth pulsing OVI Aurora bar cursor
config.default_cursor_style = 'BlinkingBar'
config.cursor_thickness = '2.4pt'
config.cursor_blink_rate = 650
config.cursor_blink_ease_in = 'EaseInOut'
config.cursor_blink_ease_out = 'EaseInOut'

-- Glowing Visual Bell pulse (instead of harsh beep)
config.audible_bell = 'Disabled'
config.visual_bell = {
  fade_in_function = 'EaseIn',
  fade_in_duration_ms = 90,
  fade_out_function = 'EaseOut',
  fade_out_duration_ms = 260,
  target = 'CursorColor',
}

-- Subtle inactive pane focus dimming
config.inactive_pane_hsb = {
  saturation = 0.85,
  brightness = is_dark and 0.78 or 0.94,
}

-- ============================================================================
-- 3. Typography (JetBrains Mono + Built-in Nerd Font Symbols & Ligatures)
-- ============================================================================
config.font = wezterm.font_with_fallback({
  { family = 'JetBrains Mono', weight = 'Medium', harfbuzz_features = { 'calt=1', 'clig=1', 'liga=1' } },
  { family = 'DejaVu Sans Mono' },
})
config.font_size = 11.5
config.line_height = 1.18
config.cell_width = 1.0

-- ============================================================================
-- 4. FavorOS Glass Geometry, Frosted Window & Animated OVI Aurora Background
-- ============================================================================
config.initial_cols = 104
config.initial_rows = 25
config.window_decorations = 'INTEGRATED_BUTTONS|RESIZE'
config.integrated_title_button_style = 'Gnome'
config.integrated_title_button_alignment = 'Right'
config.integrated_title_buttons = { 'Hide', 'Maximize', 'Close' }
config.use_fancy_tab_bar = false
config.tab_bar_at_bottom = false
config.hide_tab_bar_if_only_one_tab = false
config.tab_max_width = 30
config.show_tab_index_in_tab_bar = false
config.status_update_interval = 60000

local btn_bg = is_dark and '#0B1120' or '#E6EEF9'
config.tab_bar_style = {
  window_hide = wezterm.format({
    { Background = { Color = btn_bg } },
    { Foreground = { Color = '#F59E0B' } },
    { Text = ' ● ' },
  }),
  window_hide_hover = wezterm.format({
    { Background = { Color = btn_bg } },
    { Foreground = { Color = '#FDE047' } },
    { Text = ' ● ' },
  }),
  window_maximize = wezterm.format({
    { Background = { Color = btn_bg } },
    { Foreground = { Color = '#10B981' } },
    { Text = ' ● ' },
  }),
  window_maximize_hover = wezterm.format({
    { Background = { Color = btn_bg } },
    { Foreground = { Color = '#6EE7B7' } },
    { Text = ' ● ' },
  }),
  window_close = wezterm.format({
    { Background = { Color = btn_bg } },
    { Foreground = { Color = '#F43F5E' } },
    { Text = ' ●  ' },
  }),
  window_close_hover = wezterm.format({
    { Background = { Color = btn_bg } },
    { Foreground = { Color = '#FDA4AF' } },
    { Text = ' ●  ' },
  }),
}

config.window_padding = {
  left = 18,
  right = 18,
  top = 12,
  bottom = 12,
}

config.window_frame = {
  border_left_width = '1px',
  border_right_width = '1px',
  border_bottom_height = '1px',
  border_top_height = '1px',
  border_left_color = is_dark and 'rgba(56, 189, 248, 0.28)' or 'rgba(15, 23, 42, 0.16)',
  border_right_color = is_dark and 'rgba(99, 102, 241, 0.28)' or 'rgba(15, 23, 42, 0.16)',
  border_bottom_color = is_dark and 'rgba(168, 85, 247, 0.30)' or 'rgba(15, 23, 42, 0.16)',
  border_top_color = is_dark and 'rgba(56, 189, 248, 0.36)' or 'rgba(15, 23, 42, 0.18)',
}

-- Glass: the wallpaper drawn by the compositor shows through (no per-frame image layers,
-- which cost ~45% of a CPU core with the software renderer).
config.window_background_opacity = is_dark and 0.88 or 0.92
config.text_background_opacity = 1.0

-- ============================================================================
-- 5. FavorOS OVI Aurora Color Palette (Dark Glass / Light Frost)
-- ============================================================================
local bar_bg       = is_dark and '#0B1120' or '#E6EEF9'
local tab_bg       = is_dark and '#131C33' or '#D8E3F4'
local tab_active   = is_dark and '#1B2847' or '#FFFFFF'
local tab_fg       = is_dark and '#94A3B8' or '#475569'
local tab_fg_act   = is_dark and '#F8FAFC' or '#0F172A'

if is_dark then
  config.colors = {
    foreground = '#E2E8F0',
    background = '#0A1020',
    cursor_bg = ac.main,
    cursor_border = ac.soft,
    cursor_fg = '#060A16',
    selection_bg = ac.dim,
    selection_fg = '#F8FAFC',
    scrollbar_thumb = 'rgba(148, 163, 184, 0.28)',
    split = ac.main,
    visual_bell = ac.glow,
    ansi = {
      '#1E293B', -- black
      '#FB7185', -- red (rose)
      '#34D399', -- green (emerald)
      '#FBBF24', -- yellow (amber)
      '#38BDF8', -- blue (sky)
      '#A78BFA', -- magenta (violet)
      '#22D3EE', -- cyan (aurora)
      '#CBD5E1', -- white
    },
    brights = {
      '#475569',
      '#FDA4AF',
      '#6EE7B7',
      '#FDE68A',
      '#7DD3FC',
      '#C4B5FD',
      '#67E8F9',
      '#F8FAFC',
    },
    tab_bar = {
      background = bar_bg,
      active_tab = { bg_color = tab_active, fg_color = tab_fg_act, intensity = 'Bold' },
      inactive_tab = { bg_color = tab_bg, fg_color = tab_fg },
      inactive_tab_hover = { bg_color = '#1A2540', fg_color = '#E2E8F0' },
      new_tab = { bg_color = bar_bg, fg_color = ac.main },
      new_tab_hover = { bg_color = tab_active, fg_color = '#FFFFFF' },
    },
  }
else
  config.colors = {
    foreground = '#0F172A',
    background = '#F4F7FD',
    cursor_bg = ac.glow,
    cursor_border = ac.main,
    cursor_fg = '#FFFFFF',
    selection_bg = '#BFDBFE',
    selection_fg = '#0F172A',
    scrollbar_thumb = 'rgba(15, 23, 42, 0.22)',
    split = ac.glow,
    visual_bell = ac.main,
    ansi = {
      '#334155',
      '#E11D48',
      '#059669',
      '#D97706',
      '#0284C7',
      '#7C3AED',
      '#0891B2',
      '#64748B',
    },
    brights = {
      '#64748B',
      '#F43F5E',
      '#10B981',
      '#F59E0B',
      '#0EA5E9',
      '#8B5CF6',
      '#06B6D4',
      '#0F172A',
    },
    tab_bar = {
      background = bar_bg,
      active_tab = { bg_color = tab_active, fg_color = tab_fg_act, intensity = 'Bold' },
      inactive_tab = { bg_color = tab_bg, fg_color = tab_fg },
      inactive_tab_hover = { bg_color = '#EDF3FC', fg_color = '#0F172A' },
      new_tab = { bg_color = bar_bg, fg_color = ac.glow },
      new_tab_hover = { bg_color = tab_active, fg_color = '#0F172A' },
    },
  }
end

-- ============================================================================
-- 6. Animated Pill Tab Bar & Live Aurora Telemetry Header
-- ============================================================================
local SOLID_LEFT  = wezterm.nerdfonts.ple_left_half_circle_thick  or ''
local SOLID_RIGHT = wezterm.nerdfonts.ple_right_half_circle_thick or ''

wezterm.on('format-tab-title', function(tab, _, _, _, hover, max_width)
  local pane = tab.active_pane
  local title = tab.tab_title
  if not title or #title == 0 then
    local cwd_uri = pane.current_working_dir
    local dir = cwd_uri and cwd_uri.file_path and cwd_uri.file_path:gsub('/$', ''):gsub('^.*/', '') or ''
    if dir == 'drive_c' then dir = 'C:' end
    title = (#dir > 0) and dir or 'Терминал'
  end
  title = wezterm.truncate_right(title, math.max(10, max_width - 4))

  local bg = tab.is_active and tab_active or (hover and (is_dark and '#1A2540' or '#EDF3FC') or tab_bg)
  local fg = tab.is_active and tab_fg_act or tab_fg

  return {
    { Background = { Color = bar_bg } },
    { Foreground = { Color = bg } },
    { Text = ' ' .. SOLID_LEFT },
    { Background = { Color = bg } },
    { Foreground = { Color = tab.is_active and ac.main or tab_fg } },
    { Text = '› ' },
    { Foreground = { Color = fg } },
    { Attribute = { Intensity = tab.is_active and 'Bold' or 'Normal' } },
    { Text = title },
    { Background = { Color = bar_bg } },
    { Foreground = { Color = bg } },
    { Text = SOLID_RIGHT },
  }
end)

wezterm.on('update-status', function(window, _)
  window:set_left_status('')
  window:set_right_status('')
end)

-- Window title shown by the desktop: "Терминал — C:\Users\name".
local function windows_path(pane)
  local cwd_uri = pane.current_working_dir
  local p = cwd_uri and cwd_uri.file_path or nil
  if not p then return nil end
  p = p:gsub('/$', '')
  local root = '/var/lib/favoros/drive_c'
  if p:sub(1, #root) == root then
    local rest = p:sub(#root + 1):gsub('/', '\\')
    return 'C:' .. (#rest > 0 and rest or '\\')
  end
  return #p > 0 and p or '/'
end

wezterm.on('format-window-title', function(tab, pane)
  local path = windows_path(pane)
  return path and ('Терминал — ' .. path) or 'Терминал'
end)

-- ============================================================================
-- 7. Keybindings (tabs, splits, search, clipboard, fullscreen)
-- ============================================================================
config.keys = {
  { key = 't', mods = 'CTRL|SHIFT', action = act.SpawnTab 'CurrentPaneDomain' },
  { key = 'w', mods = 'CTRL|SHIFT', action = act.CloseCurrentPane { confirm = false } },
  { key = 'd', mods = 'CTRL|SHIFT', action = act.SplitHorizontal { domain = 'CurrentPaneDomain' } },
  { key = 'e', mods = 'CTRL|SHIFT', action = act.SplitVertical { domain = 'CurrentPaneDomain' } },
  { key = 'f', mods = 'CTRL|SHIFT', action = act.Search 'CurrentSelectionOrEmptyString' },
  { key = 'c', mods = 'CTRL|SHIFT', action = act.CopyTo 'Clipboard' },
  { key = 'v', mods = 'CTRL|SHIFT', action = act.PasteFrom 'Clipboard' },
  { key = 'F11', mods = 'NONE', action = act.ToggleFullScreen },
}

return config
