# FavorOS bash: environment, a quiet coloured prompt with Windows-style paths, completion and
# history. Installed as /etc/bash.bashrc (interactive shells) and /etc/profile.d/favoros.sh.

# --- Environment (also for SSH sessions and scripts that source it) -------------------------
if [ -f /etc/favor-release ]; then
    export FAVOR_ROOT=/var/lib/favoros
    export FLATPAK_USER_DIR=/var/lib/favoros/flatpak
    export SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt
    export GIO_EXTRA_MODULES=/usr/lib/$(uname -m)-linux-gnu/gio/modules
    export WAYLAND_DISPLAY="${WAYLAND_DISPLAY:-favor-0}"
    case ":$PATH:" in *:/opt/favoros/runtime/bin:*) ;; *) PATH="/opt/favoros/runtime/bin:/usr/sbin:/usr/bin:/sbin:/bin:$PATH" ;; esac
    # Console programs installed into distro boxes (`apt install mc`, then `mc`): last on PATH.
    case ":$PATH:" in *:/var/lib/favoros/boxes/bin:*) ;; *) PATH="$PATH:/var/lib/favoros/boxes/bin" ;; esac
    # Commands FavorOS has as well: the version chosen for the terminal (favor-box choices).
    case ":$PATH:" in *:/var/lib/favoros/boxes/bin-first:*) ;; *) PATH="/var/lib/favoros/boxes/bin-first:$PATH" ;; esac
    export PATH
fi

# Interactive shells only from here on.
case $- in *i*) ;; *) return 0 2>/dev/null || exit 0 ;; esac

# Serial and kernel consoles (debugging, test tools): a plain prompt, no colours or titles.
case "$(tty 2>/dev/null)" in
    /dev/ttyS*|/dev/console)
        PS1='C:\> '
        bind 'set enable-bracketed-paste off' 2>/dev/null
        return 0 2>/dev/null || exit 0 ;;
esac

# --- Theme: the colours follow Settings → Appearance (dark / light) --------------------------
# The person's own settings file when there is one (Settings saves there), else the shared one.
__favor_dark=1
__favor_theme="${FAVOR_ROOT:-/var/lib/favoros}/system/favor-user-$(id -un 2>/dev/null).toml"
[ -r "$__favor_theme" ] || __favor_theme="${FAVOR_ROOT:-/var/lib/favoros}/system/favor.toml"
if grep -qE '^\s*dark\s*=\s*false' "$__favor_theme" 2>/dev/null; then
    __favor_dark=0
fi
unset __favor_theme
if [ "$__favor_dark" = 1 ]; then
    __c_path='\[\e[38;2;148;163;184m\]' __c_ok='\[\e[1;38;2;56;189;248m\]' __c_dim=$'\e[38;2;100;116;139m'
    __c_accent=$'\e[38;2;56;189;248m'
else
    __c_path='\[\e[38;2;71;85;105m\]' __c_ok='\[\e[1;38;2;2;132;199m\]' __c_dim=$'\e[38;2;100;116;139m'
    __c_accent=$'\e[38;2;2;132;199m'
fi
__c_err='\[\e[1;38;2;251;113;133m\]' __c_off='\[\e[0m\]'

# --- Prompt: "C:\Users\Alex › " ---------------------------------------------------------------
__favor_path() {
    local p="$PWD" root=/var/lib/favoros/drive_c
    if [[ "$p" == "$root"* ]]; then
        local rest="${p#"$root"}"
        rest="${rest//\//\\}"
        printf 'C:%s' "${rest:-\\}"
    elif [[ "$p" == "$HOME" ]]; then
        printf '~'
    else
        printf '%s' "$p"
    fi
}

# Long commands report how long they took (like fish's right prompt).
__favor_t0="" __favor_armed=""
# Starts the timer at the first command after a prompt (not while the prompt itself runs).
__favor_preexec() {
    [[ -n "$__favor_armed" ]] || return 0
    __favor_armed=""
    __favor_t0="${EPOCHREALTIME:-}"
}
trap '__favor_preexec' DEBUG
__favor_prompt() {
    local st=$? took=""
    if [[ -n "$__favor_t0" && -n "${EPOCHREALTIME:-}" ]]; then
        local ms=$(( (${EPOCHREALTIME/[.,]/} - ${__favor_t0/[.,]/}) / 1000 ))
        local unit=s
        case "${LANG:-}" in ru*|uk*) unit=с ;; esac
        (( ms >= 1000 )) && took=$(printf '%d.%d %s' $((ms / 1000)) $(((ms % 1000) / 100)) "$unit")
    fi
    __favor_t0=""
    [[ -n "$took" ]] && printf '%s%s\e[0m\n' "$__c_dim" "$took"
    local arrow="$__c_ok"
    (( st != 0 )) && arrow="$__c_err"
    PS1="${__c_path}\$(__favor_path) ${arrow}›${__c_off} "
    # Window title: "Terminal — C:\Users\Alex".
    printf '\e]0;%s\a' "$(__favor_path)"
    __favor_armed=1
}
PROMPT_COMMAND=__favor_prompt

# --- Completion and history --------------------------------------------------------------------
# bash-completion 2.16 looks up `_xspecs[$cmd]` without declaring it, so bash takes it for an
# indexed array: a command that is no valid name (Cyrillic typed in the wrong layout) printed
# "arithmetic syntax error" on Tab. Empty and associative, it is a plain lookup.
declare -gA _xspecs 2>/dev/null
[ -r /usr/share/bash-completion/bash_completion ] && . /usr/share/bash-completion/bash_completion
HISTSIZE=10000
HISTFILESIZE=20000
HISTCONTROL=ignoreboth:erasedups
shopt -s histappend checkwinsize cdspell autocd globstar 2>/dev/null

# --- Colours for ls, grep, less ------------------------------------------------------------
alias ls='ls --color=auto'
alias grep='grep --color=auto'
export LESS='-R --mouse'

# --- FavorOS commands ---------------------------------------------------------------------
alias ll='ls -la --color=auto'
alias la='ls -A --color=auto'
alias cls='clear'
alias ..='cd ..'
sysinfo() {
    echo "FavorOS $(. /etc/favor-release 2>/dev/null; echo "${VERSION_ID:-}") · Linux $(uname -r)"
    awk '/MemTotal/ {t=$2} /MemAvailable/ {a=$2} END { if (t>0) printf "RAM: %.1f / %.1f GB\n", (t-a)/1048576, t/1048576 }' /proc/meminfo
    ip -4 -o addr show 2>/dev/null | awk '$2 != "lo" { sub(/\/.*/, "", $4); print "IP: " $4 " (" $2 ")" }'
}
monitor() { (favor-monitor >/dev/null 2>&1 &) ; }
firewall() { (favor-firewall >/dev/null 2>&1 &) ; }
alias taskmgr=monitor
alias fw=firewall
# `help` lists the FavorOS commands; `help -b …` is bash's own help.
help() {
    if [[ "$1" == "-b" ]]; then shift; builtin help "$@"; return; fi
    case "${LANG:-}" in
        ru*) printf '%s\n' "  sysinfo      — сведения о системе" "  monitor      — диспетчер задач" \
                 "  firewall     — брандмауэр" "  favor update — обновление системы" "  help -b …    — справка по командам bash" ;;
        uk*) printf '%s\n' "  sysinfo      — відомості про систему" "  monitor      — диспетчер завдань" \
                 "  firewall     — брандмауер" "  favor update — оновлення системи" "  help -b …    — довідка з команд bash" ;;
        *)   printf '%s\n' "  sysinfo      — system summary" "  monitor      — task manager" \
                 "  firewall     — firewall" "  favor update — update the system" "  help -b …    — help on bash commands" ;;
    esac
}

# --- Windows commands on the same line (PowerShell, cmd): the FavorOS Terminal only -----------
if [[ "${TERM_PROGRAM:-}" == favor-terminal && "${FAVOR_TERM_WINDOWS:-1}" != 0 && -z "${SSH_CONNECTION:-}" \
    && "${BASH_VERSINFO[0]:-0}" -ge 5 && -r /usr/share/favoros/bash/favor-windows.bash ]] && ! declare -F __fw_enter >/dev/null; then
    . /usr/share/favoros/bash/favor-windows.bash
fi

# --- Greeting --------------------------------------------------------------------------------
if [[ -z "${FAVOR_NO_GREETING:-}" && "$SHLVL" == 1 ]]; then
    printf '%s  FavorOS%s  ·  %s  ·  help\e[0m\n\n' "$__c_accent" "$__c_dim" "$(hostname 2>/dev/null || echo FavorOS-PC)"
fi
