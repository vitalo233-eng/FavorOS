# FavorOS 0.5 — Fish 4.x Aurora Interactive Shell Theme & Helpers
# Installed into /etc/fish/conf.d/favoros.fish

# Ensure core FavorOS environment variables are always present (including SSH sessions!)
if test -f /etc/favor-release -o -f /etc/favor-release
    set -gx FAVOR_ROOT /var/lib/favoros
    set -gx FLATPAK_USER_DIR /var/lib/favoros/flatpak
    set -gx SSL_CERT_FILE /etc/ssl/certs/ca-certificates.crt
    set -gx GIO_EXTRA_MODULES /usr/lib/(uname -m)-linux-gnu/gio/modules
    set -gx XDG_RUNTIME_DIR /run
    set -gx WAYLAND_DISPLAY favor-0
    # First: commands with a version chosen for the terminal (favor-box choices).
    fish_add_path -g /var/lib/favoros/boxes/bin-first /opt/favoros/runtime/bin /usr/sbin /usr/bin /sbin /bin
end

# Only apply TrueColor theme, prompt, and greeting in interactive sessions
status is-interactive; or return

# Detect FavorOS Dark / Light theme from favor-settings.toml
set -g __favor_dark 1
set -l __favor_cfg_path "$FAVOR_ROOT/system/favor-settings.toml"
if test -z "$FAVOR_ROOT"
    if test -r /var/lib/favoros/system/favor-settings.toml
        set __favor_cfg_path /var/lib/favoros/system/favor-settings.toml
    else
        set __favor_cfg_path "$HOME/.local/share/favoros/system/favor-settings.toml"
    end
end
if test -r "$__favor_cfg_path"
    if grep -qE '^\s*dark_mode\s*=\s*false' "$__favor_cfg_path" 2>/dev/null
        set -g __favor_dark 0
    end
end

# ============================================================================
# 1. FavorOS OVI Aurora TrueColor Syntax Highlighting (Dark & Light)
# ============================================================================
if test "$__favor_dark" -eq 1
    set -g fish_color_normal e2e8f0
    set -g fish_color_command 38bdf8 --bold
    set -g fish_color_keyword a78bfa --bold
    set -g fish_color_quote 34d399
    set -g fish_color_redirection 22d3ee
    set -g fish_color_end 818cf8
    set -g fish_color_error fb7185 --bold
    set -g fish_color_param cbd5e1
    set -g fish_color_option c084fc
    set -g fish_color_comment 64748b --italics
    set -g fish_color_selection --background=1e3a5f
    set -g fish_color_operator 38bdf8
    set -g fish_color_escape fbbf24
    set -g fish_color_autosuggestion 64748b
    set -g fish_color_cwd 38bdf8 --bold
    set -g fish_color_valid_path --underline
    set -g fish_color_cancel fb7185
    set -g fish_pager_color_progress 38bdf8 --background=0f172a
    set -g fish_pager_color_prefix 22d3ee --bold --underline
    set -g fish_pager_color_completion e2e8f0
    set -g fish_pager_color_description 94a3b8
    set -g fish_pager_color_selected_background --background=1b2847
else
    set -g fish_color_normal 0f172a
    set -g fish_color_command 0284c7 --bold
    set -g fish_color_keyword 7c3aed --bold
    set -g fish_color_quote 059669
    set -g fish_color_redirection 0891b2
    set -g fish_color_end 4f46e5
    set -g fish_color_error e11d48 --bold
    set -g fish_color_param 334155
    set -g fish_color_option 7c3aed
    set -g fish_color_comment 64748b --italics
    set -g fish_color_selection --background=bfdbfe
    set -g fish_color_operator 0284c7
    set -g fish_color_escape d97706
    set -g fish_color_autosuggestion 94a3b8
    set -g fish_color_cwd 0284c7 --bold
    set -g fish_color_valid_path --underline
    set -g fish_color_cancel e11d48
    set -g fish_pager_color_progress 0284c7 --background=e2e8f0
    set -g fish_pager_color_prefix 0284c7 --bold --underline
    set -g fish_pager_color_completion 0f172a
    set -g fish_pager_color_description 475569
    set -g fish_pager_color_selected_background --background=dbeafe
end

# ============================================================================
# 2. Greeting and prompt (Windows-style C:\ paths, quiet and compact)
# ============================================================================
function __favor_path
    set -l p (pwd)
    set -l root /var/lib/favoros/drive_c
    if string match -q -- "$root*" $p
        set -l rest (string replace -- $root '' $p | string replace -a / '\\')
        test -z "$rest"; and set rest '\\'
        echo "C:$rest"
    else if test "$p" = "$HOME"
        echo '~'
    else
        echo $p
    end
end

function fish_title
    echo "Терминал — "(__favor_path)
end

function fish_greeting
    set -l host (hostname 2>/dev/null; or echo "FavorOS-PC")
    if test "$__favor_dark" -eq 1
        set_color 38bdf8
    else
        set_color 0284c7
    end
    printf '  FavorOS 0.5'
    set_color 64748b
    printf '  ·  %s  ·  help — команды\n\n' $host
    set_color normal
end

function fish_prompt
    set -l last_status $status
    if test "$__favor_dark" -eq 1
        set_color 94a3b8
    else
        set_color 475569
    end
    printf '%s ' (__favor_path)
    if test $last_status -eq 0
        if test "$__favor_dark" -eq 1
            set_color --bold 38bdf8
        else
            set_color --bold 0284c7
        end
    else
        set_color --bold fb7185
    end
    printf '› '
    set_color normal
end

function fish_right_prompt
    set -l dur $CMD_DURATION
    if test -n "$dur" -a "$dur" -ge 1000
        set_color 64748b
        printf '%.1f с' (math "$dur / 1000")
        set_color normal
    end
end

# ============================================================================
# 4. Handy FavorOS Commands & Aliases
# ============================================================================
function firewall --description 'Open the FavorOS Firewall app'
    if test -x /usr/bin/favor-firewall
        /usr/bin/favor-firewall >/dev/null 2>&1 &
        disown 2>/dev/null
    else
        echo "favor-firewall: not found (/usr/bin/favor-firewall)"
    end
end
alias fw='firewall'

function monitor --description 'Открыть системный монитор Mission Center (FavorOS Aurora)'
    if test -x /usr/bin/missioncenter
        /usr/bin/missioncenter >/dev/null 2>&1 &
        disown 2>/dev/null
    else
        echo "Mission Center не найден (/usr/bin/missioncenter)"
    end
end
alias taskmgr='monitor'

function sysinfo --description 'Краткая сводка FavorOS'
    echo "FavorOS 0.5 · ядро "(uname -r)
    awk '/MemTotal/ {t=$2} /MemAvailable/ {a=$2} END { if (t>0) printf "ОЗУ: %.1f из %.1f ГБ\n", (t-a)/1048576, t/1048576 }' /proc/meminfo
    ip -4 -o addr show 2>/dev/null | awk '$2 != "lo" { sub(/\/.*/, "", $4); print "IP: " $4 " (" $2 ")" }'
end

function help --description 'Основные команды FavorOS'
    echo "  sysinfo   — сведения о системе"
    echo "  monitor   — диспетчер задач"
    echo "  firewall  — брандмауэр"
    echo "  favor update — обновление системы"
end

alias ll='ls -la --color=auto'
alias la='ls -A --color=auto'
alias cls='clear'
alias ..='cd ..'
