# Windows commands in the Terminal: Linux, PowerShell and cmd on one input line.
# Read by favoros.bashrc in an interactive bash of the FavorOS Terminal only; scripts, SSH logins,
# other shells and containers never see it. Off: Terminal settings, or FAVOR_TERM_WINDOWS=0.
#
# Enter calls __fw_enter before bash parses the line (bash would eat `$_` and `C:\dir`).
# A line without Windows commands goes on untouched. In others every Windows part is replaced by a
# call that gets its text as it was typed: `Get-Process | grep fire` becomes `__fw_ps 0 | grep fire`.
# A name that Linux has (ls, sort, curl, find) is always the Linux one.

__fw_wine=${FAVOR_WINE:-/opt/favoros/runtime/bin/wine}
__fw_prefix=${WINEPREFIX:-${FAVOR_ROOT:-/var/lib/favoros}/wineprefix}
__fw_pwsh=${FAVOR_PWSH:-/opt/favoros/powershell/pwsh.exe}
__fw_client=${FAVOR_PS:-/usr/bin/favor-ps}

# Commands of cmd.exe and Windows console tools; used only where Linux has no such command.
declare -gA __fw_cmds=()
for __fw_w in assoc attrib bitsadmin cacls certutil choice clip color comp copy cscript del dir driverquery \
    erase findstr forfiles ftype getmac icacls ipconfig label md mklink mode move msiexec msinfo32 net \
    netsh nslookup pause rd reg regedit regsvr32 ren robocopy rundll32 sc schtasks setx start systeminfo \
    takeown taskkill tasklist title tree tzutil ver vol wevtutil where winver wmic wscript xcopy; do
    __fw_cmds[$__fw_w]=1
done
# Approved verbs of PowerShell and its short names that Linux does not have.
declare -gA __fw_verbs=()
for __fw_w in add approve assert backup block build checkpoint clear close compare complete compress \
    confirm connect convert convertfrom convertto copy debug deny deploy disable disconnect dismount edit \
    enable enter exit expand export find foreach format get grant group hide import initialize install \
    invoke join limit lock measure merge mount move new open optimize out ping pop protect publish push \
    read receive redo register remove rename repair request reset resize resolve restart restore resume \
    revoke save search select send set show skip sort split start step stop submit suspend switch sync tee \
    test trace unblock undo uninstall unlock unprotect unpublish unregister update use wait watch where write; do
    __fw_verbs[$__fw_w]=1
done
declare -gA __fw_alias=()
for __fw_w in gc gci gcm gcim gcs gi gin gip gjb gl gm gmo gp gps gsv gtz gu gv gwmi icim iex ihy ii ipmo \
    irm iwr ni nv ogv oh throw rcjb rjb rmo rni rnp rp rv rvpa sajb saps sasv sbp sls spjb spps spsv sv; do
    __fw_alias[$__fw_w]=1
done
unset __fw_w

declare -gA __fw_user=()       # functions and aliases made in the PowerShell of this tab
declare -ga __fw_parts=()     # Windows parts of the current line, as typed
__fw_typed=""                 # keys pressed during a PowerShell command that did not read them

__fw_testing=${FAVOR_WINDOWS_TEST:-}
__fw_has() { type -t -- "$1" >/dev/null 2>&1; }

# Patterns are kept in variables: bash reads quotes and brackets inside [[ =~ ]] by its own rules.
__fw_re_assign='^\$(\{[^}]+\}|[A-Za-z_][A-Za-z0-9_:]*)([.[][^=|;]*)?[[:space:]]*([-+*/%]|\?\?)?=([^=~]|$)'
__fw_re_envvar='^\$(env|global|script|using|variable|function|HKLM|HKCU|[A-Za-z]):[A-Za-z_]'
__fw_re_var='^\$([A-Za-z_][A-Za-z0-9_]*)(.*)$'
__fw_re_type='^\[[A-Za-z][A-Za-z0-9_.]*(\[[A-Za-z0-9_.,]*\])?\]([:$"(@'\''[0-9]|$)'
__fw_re_block='^(if|while|switch|foreach|for|try|do|function|filter|class|enum|param|using|trap|begin|process)([[:space:]({]|$)'
__fw_re_cond='^(if|while|switch)[[:space:]]*\(.*\)[[:space:]]*(\{|$)'
__fw_re_foreach='^foreach[[:space:]]*\([[:space:]]*\$[A-Za-z_][A-Za-z0-9_]*[[:space:]]+in[[:space:]]'
__fw_re_for='^for[[:space:]]*\([[:space:]]*\$'
__fw_re_func='^(function|filter)[[:space:]]+[A-Za-z]+-[A-Za-z][A-Za-z0-9]*[[:space:]]*(\(|\{|$)'
# `function f($x) …`, `function f { param(…) }`: arguments bash does not have.
__fw_re_func2='^((function|filter)[[:space:]]+[A-Za-z_][A-Za-z0-9_]*[[:space:]]*(\([[:space:]]*[[$]|\{[[:space:]]*param[[:space:]]*\()|filter[[:space:]]+[A-Za-z_][A-Za-z0-9_]*[[:space:]]*\{)'
__fw_re_using='^using[[:space:]]+(namespace|module|assembly)[[:space:]]'
__fw_re_try='^try[[:space:]]*\{'
__fw_re_paren='^\([[:space:]]*(\$|\[|@|\(|[0-9"'\'']|[A-Za-z]+-[A-Za-z])'
__fw_re_range='^[0-9]+\.\.[0-9]+([[:space:]]*(\||$))'
__fw_re_math='^-?[0-9][0-9.]*([KMGTP]B)?[[:space:]]*([-+*/%]|-[a-z]+)[[:space:]]*[-(]?[0-9$][0-9.]*([KMGTP]B)?'
__fw_re_string='^("[^"]*"|'\''[^'\'']*'\'')([[:space:]]*,[[:space:]]*("[^"]*"|'\''[^'\'']*'\''))*[[:space:]]*(\||-(f|split|join|replace|match|like|eq|ne)[[:space:]])'
__fw_re_text='^"([^"\\`]*\$[^"\\`]*)"[[:space:]]*$'
__fw_re_call='^[.&][[:space:]]+(["$({]|'\''|[^[:space:]]+\.ps1([[:space:]]|$))'
__fw_re_ps1='^[^[:space:]"'\'']+\.[Pp][Ss]1$'
__fw_re_verb='^([A-Za-z]+)-([A-Za-z][A-Za-z0-9]*)$'
__fw_re_drive='^([A-Za-z]):$'
__fw_re_plain='^[^]\\'\''"`|&;(){}[<'$'\n''#$]+'

# Whose is the command at the start of $1? REPLY = linux, ps, cmd or cd.
# $2: "ps" when it reads the output of a PowerShell command, "after" when it follows one.
__fw_head() {
    local t=$1 after=${2:-} w lower
    REPLY=linux
    [[ -n $t ]] || return 0
    w=${t%%[[:space:]|;&<>]*}
    lower=${w,,}

    # Most commands: a plain name that Linux has.
    if [[ $w == [a-z/]* && $w != *.[Pp][Ss]1 && $after != ps ]]; then
        case $w in
            cd*|chdir|if|while|switch|foreach|for|try|function|filter|using|cmd|powershell|pwsh) ;;
            *) __fw_has "$w" && return 0 ;;
        esac
    fi

    if [[ -n $__fw_ps_on ]]; then
        case $t in
            '$'*)
                if [[ $t =~ $__fw_re_assign || $t =~ $__fw_re_envvar ]]; then REPLY=ps; return 0; fi
                # `$x`, `$x.Name`, `$x | …`: bash's own variable stays with bash.
                if [[ $t =~ $__fw_re_var && ! -v ${BASH_REMATCH[1]} ]]; then REPLY=ps; fi
                return 0 ;;
            '['*)
                [[ $t =~ $__fw_re_type ]] && REPLY=ps
                return 0 ;;
            '@('*|'@{'*|'@"'*|"@'"*) REPLY=ps; return 0 ;;
            '('*)
                [[ $t != '(('* && $t =~ $__fw_re_paren ]] && REPLY=ps
                [[ $t == '(('* && $t =~ [A-Za-z]-[A-Z] ]] && REPLY=ps
                # `(ls -la)` is a subshell of bash; so is one with a command Linux has.
                if [[ $REPLY == ps && $t =~ ^\([[:space:]]*([A-Za-z]+-[A-Za-z0-9]+) ]] && __fw_has "${BASH_REMATCH[1]}"; then REPLY=linux; fi
                return 0 ;;
            [0-9-]*)
                if [[ $t =~ $__fw_re_range ]]; then REPLY=ps; return 0; fi
                if [[ $t =~ $__fw_re_math ]] && ! __fw_has "$w"; then REPLY=ps; return 0; fi ;;
            [\"\']*)
                if [[ $after == after && $t =~ ^(\"[^\"]*\"|\'[^\']*\')[[:space:]]*(\;|$) ]]; then
                    REPLY=ps   # Get-Process | …; "done"
                elif [[ $t =~ $__fw_re_string ]]; then
                    # `"a" | cat` runs a program called a; `"a" | Out-File x` is a string.
                    if [[ ${BASH_REMATCH[0]} == *'|' ]]; then
                        t=${t:${#BASH_REMATCH[0]}}; t=${t#"${t%%[![:space:]]*}"}
                        __fw_head "$t" ps
                    else REPLY=ps; fi
                elif [[ $t =~ $__fw_re_text ]]; then
                    # `"n = $n"`: text with a variable bash does not have.
                    lower=${BASH_REMATCH[1]}
                    while [[ $lower =~ \$[\({]?([A-Za-z_][A-Za-z0-9_]*)(.*)$ ]]; do
                        lower=${BASH_REMATCH[2]}
                        if [[ ! -v ${BASH_REMATCH[1]} ]]; then REPLY=ps; break; fi
                    done
                fi
                return 0 ;;
            '& '*|'. '*)
                [[ $t =~ $__fw_re_call ]] && REPLY=ps
                [[ $t == '. '* && $t != *.[Pp][Ss]1* ]] && REPLY=linux
                return 0 ;;
        esac
        if [[ $t =~ $__fw_re_block ]]; then
            if [[ $t =~ $__fw_re_foreach || $t =~ $__fw_re_for || $t =~ $__fw_re_func || $t =~ $__fw_re_func2 || $t =~ $__fw_re_using \
                || $t =~ $__fw_re_try ]]; then REPLY=ps; return 0; fi
            if [[ $t =~ $__fw_re_cond && ! $t =~ [[:space:]\;](then|do)([[:space:]\;]|$) ]]; then REPLY=ps; return 0; fi
        fi
        if [[ $w =~ $__fw_re_ps1 ]]; then REPLY=ps; return 0; fi
        if [[ $after == ps ]]; then
            case $lower in
                %|%\{*|\?|\?\{*|where|where\{*|select|group|measure|foreach|foreach\{*|ft|fl|fw|compare) REPLY=ps; return 0 ;;
                sort) __fw_ps_sort "${t#"$w"}" && { REPLY=ps; return 0; } ;;
            esac
        fi
        if [[ $w =~ $__fw_re_verb && -n ${__fw_verbs[${BASH_REMATCH[1],,}]:-} ]] && ! __fw_has "$w"; then
            # Written as cmdlets are (Get-Process), or a known cmdlet in any case (get-process).
            if [[ $w == [A-Z]*-[A-Z]* ]] || __fw_known "$w"; then REPLY=ps; return 0; fi
        fi
        if [[ -n $lower && -n ${__fw_alias[$lower]:-}${__fw_user[$lower]:-} ]] && ! __fw_has "$w"; then REPLY=ps; return 0; fi
        case $lower in
            powershell|powershell.exe|pwsh|pwsh.exe) REPLY=pwsh; return 0 ;;
        esac
    fi

    if [[ -n $__fw_cmd_on ]]; then
        case $lower in
            cd|chdir|cd..|cd\\)
                [[ $t =~ ^[A-Za-z]+[[:space:]]+(/[Dd][[:space:]]+)?\"?[A-Za-z]:([\\/\"]|[[:space:]]|$) || $lower == 'cd\' ]] && REPLY=cd
                return 0 ;;
            cmd|cmd.exe) REPLY=cmd; return 0 ;;
        esac
        if [[ $w =~ $__fw_re_drive && $t == "$w" ]]; then REPLY=cd; return 0; fi
        lower=${lower%.exe}; lower=${lower%.com}
        if [[ -n ${__fw_cmds[$lower]:-} ]] && ! __fw_has "$w"; then REPLY=cmd; fi
    fi
    return 0
}

# `sort` after a PowerShell command: `sort CPU -Descending` sorts objects, `sort -k2` lines.
__fw_ps_sort() {
    local a=$1
    [[ $a =~ (^|[[:space:]])-([Dd]esc|[Pp]rop|[Uu]nique|[Tt]op|[Bb]ottom) || $a == *'{'* ]] && return 0
    a=${a//[[:space:]]/}
    [[ $a =~ ^[A-Za-z_][A-Za-z0-9_,]*$ && ! -e $a ]]
}

# Splits $1 into commands and what stands between them: | || && ; & and new lines outside of
# quotes and brackets. Fills __fw_seg (text), __fw_sep (what follows it), __fw_cls (whose it is).
# Returns 1 when the line is bash's own as a whole.
__fw_split() {
    local s=$1 seg="" c n depth=0 cls="" q before="" word i
    __fw_seg=() __fw_sep=() __fw_cls=() __fw_open=""
    while [[ -n $s ]]; do
        if [[ -z $cls ]]; then
            # The start of a command: blanks belong to the text, then decide whose it is.
            while [[ $s == [[:space:]]* ]]; do seg+=${s:0:1}; s=${s:1}; done
            [[ -n $s ]] || break
            # `time Get-Process`, `! ver`: words of bash in front of any command.
            if [[ $s == [t!]* && $s =~ ^(time([[:space:]]+-p)?|!)[[:space:]]+ ]]; then
                __fw_seg+=("$seg${BASH_REMATCH[0]}") __fw_sep+=("") __fw_cls+=(linux)
                seg="" s=${s:${#BASH_REMATCH[0]}}
                [[ -n $s ]] || return 1
            fi
            __fw_head "$s" "$before"; cls=$REPLY
            if [[ $cls == linux ]]; then
                word=${s%%[[:space:]\;|&]*}
                case $word in
                    for|while|until|if|case|select|function|time|\{|\(\(*|\[\[|\!|coproc|*\(\)) return 1 ;;
                esac
            elif [[ $s == '&'* || $s == '$'* || $s == '#'* ]]; then
                seg+=${s:0:1}; s=${s:1}; continue
            fi
        fi
        if [[ $s =~ $__fw_re_plain ]]; then
            seg+=${BASH_REMATCH[0]}; s=${s:${#BASH_REMATCH[0]}}; continue
        fi
        c=${s:0:1} n=${s:1:1}
        case $c in
            \\)
                # Windows paths: a backslash is a letter there.
                if [[ $cls == linux ]]; then seg+=${s:0:2}; s=${s:2}; else seg+=$c; s=${s:1}; fi
                continue ;;
            \`)
                if [[ $cls == ps ]]; then
                    [[ ${#s} == 1 ]] && __fw_open=1
                    seg+=${s:0:2}; s=${s:2}; continue
                elif [[ $cls == linux ]]; then
                    q=${s:1}
                    [[ $q == *\`* ]] || return 1
                    q=\`${q%%\`*}\`; seg+=$q; s=${s:${#q}}; continue
                fi ;;
            \")
                i=1
                while :; do
                    case ${s:i:1} in
                        '') __fw_open=1; [[ $cls == linux ]] && return 1; break ;;
                        \\) [[ $cls == linux ]] && ((i++)) ;;
                        \`) [[ $cls == ps ]] && ((i++)) ;;
                        \") break ;;
                    esac
                    ((i++))
                done
                seg+=${s:0:i+1}; s=${s:i+1}; continue ;;
            \')
                if [[ $cls != cmd ]]; then
                    q=${s:1}
                    if [[ $q != *\'* ]]; then
                        [[ $cls == linux ]] && return 1
                        __fw_open=1; seg+=$s; s=""; continue
                    fi
                    q=\'${q%%\'*}\'; seg+=$q; s=${s:${#q}}; continue
                fi ;;
            '#')
                # A comment, to the end of the line.
                if [[ $cls != cmd && ( -z $seg || $seg == *[[:space:]] ) ]]; then
                    q=${s%%$'\n'*}; seg+=$q; s=${s:${#q}}; continue
                fi ;;
            '<')
                # A here-document takes the lines below: only bash can read them.
                [[ $cls == linux && $n == '<' && ${s:2:1} != '<' ]] && return 1 ;;
            '('|'{'|'[') ((depth++)) ;;
            ')'|'}'|']') ((depth > 0)) && ((depth--)) ;;
            '|'|'&'|';'|$'\n')
                if ((depth == 0)); then
                    q=$c
                    if [[ $c == '|' && $n == '&' && $cls == linux ]]; then q='|&'
                    elif [[ $c == [\|\&] && $n == "$c" ]]; then q=$c$c
                    elif [[ $c == '&' && ( $n == '>' || $seg == *[\<\>] ) ]]; then q=""   # &> and 2>&1
                    elif [[ $c == ';' && $n == ';' ]]; then return 1
                    fi
                    if [[ -n $q ]]; then
                        __fw_seg+=("$seg") __fw_sep+=("$q") __fw_cls+=("$cls")
                        before=""
                        if [[ $q == '|' ]]; then before=$cls
                        elif [[ $cls == ps && $q != '&' ]]; then before=after; fi
                        seg="" cls="" s=${s:${#q}}; continue
                    fi
                fi ;;
        esac
        seg+=$c; s=${s:1}
    done
    if [[ -n $seg || ${#__fw_seg[@]} == 0 ]]; then
        __fw_seg+=("$seg") __fw_sep+=("") __fw_cls+=("${cls:-blank}")
    fi
    ((depth > 0)) && __fw_open=1
    # `Get-Process |` waits for the next command.
    [[ ${cls:-blank} == blank && ${#__fw_sep[@]} -gt 0 && $before == ps ]] && __fw_open=1
    return 0
}

# Turns the line $1 into __fw_run, what bash runs instead. Returns 1 when nothing in it is for
# Windows, 2 when a PowerShell command is not finished yet (Enter makes a new line).
__fw_plan() {
    local -a __fw_seg __fw_sep __fw_cls
    local __fw_open i j n first c text win="" sep pipe_ps
    # Most lines: one Linux command without anything to look at.
    if [[ $1 == [a-z]* && $1 != *[\|\&\;\$\(\{\[$'\n']* && $1 != c[dh]* ]]; then
        c=${1%%[[:space:]<>]*}
        [[ $c != *.* && $c != time ]] && type -t -- "$c" >/dev/null && [[ -z $__fw_testing ]] && return 1
    fi
    __fw_parts=() __fw_run=""
    __fw_split "$1" || return 1
    n=${#__fw_seg[@]}

    # `$x = ls | Select-String a`: what is assigned is PowerShell's to the end of the pipeline.
    pipe_ps=""
    for ((i = 0; i < n; i++)); do
        if [[ ${__fw_cls[i]} == ps && ${__fw_seg[i]#"${__fw_seg[i]%%[![:space:]]*}"} =~ $__fw_re_assign ]]; then pipe_ps=1; fi
        [[ -n $pipe_ps && ${__fw_cls[i]} != blank ]] && __fw_cls[i]=ps
        [[ ${__fw_sep[i]} == '|' ]] || pipe_ps=""
        case ${__fw_cls[i]} in ps|cmd|cd|pwsh) win=1 ;; esac
    done
    [[ -n $win ]] || return 1
    if [[ -n $__fw_open ]]; then
        for ((i = n - 1; i >= 0; i--)); do [[ ${__fw_cls[i]} == blank ]] || break; done
        ((i >= 0)) && [[ ${__fw_cls[i]} == ps ]] && return 2
    fi

    for ((i = 0; i < n; i++)); do
        c=${__fw_cls[i]} text=${__fw_seg[i]} sep=${__fw_sep[i]}
        case $c in
            ps|cmd)
                # Neighbours of the same kind run together: objects pass between PowerShell
                # commands, `&` and `|` are cmd's own between two commands of cmd.
                first=$i
                while ((i + 1 < n)) && [[ ${__fw_cls[i+1]} == "$c" && $sep != '|&' ]]; do
                    if [[ $sep != '|' ]]; then
                        # Not when one of them is in a pipe with Linux.
                        ((first > 0)) && [[ ${__fw_sep[first-1]} == '|'* && ${__fw_sep[first-1]} != '||' ]] && break
                        for ((j = i + 1; j + 1 < n; j++)); do [[ ${__fw_sep[j]} == '|' && ${__fw_cls[j+1]} == "$c" ]] || break; done
                        [[ ${__fw_sep[j]} == '|' ]] && break
                        [[ $c == cmd && $sep != '&'* && $sep != '||' ]] && break
                    fi
                    ((i++)); text+=$sep${__fw_seg[i]}; sep=${__fw_sep[i]}
                done
                __fw_run+="__fw_$c ${#__fw_parts[@]}"
                __fw_parts+=("$text")
                # The rest of a comment or a closed block must not reach bash.
                [[ -n $sep ]] && __fw_run+=" " ;;
            cd|pwsh)
                __fw_run+="__fw_$c ${#__fw_parts[@]} "
                __fw_parts+=("$text") ;;
            *) __fw_run+=$text ;;
        esac
        __fw_run+=$sep
    done
    return 0
}

# --- What runs the parts -----------------------------------------------------------------------

# Commands of Windows: text $1 as typed. In a pipe they read and write UTF-8 like Linux.
__fw_cmd() {
    local line=${__fw_parts[$1]} utf8=""
    line=${line#"${line%%[![:space:]]*}"}
    [[ -t 0 && -t 1 ]] || utf8=1
    if [[ $line =~ ^[Cc][Mm][Dd](\.[Ee][Xx][Ee])?([[:space:]]+(.*))?$ ]]; then
        line=${BASH_REMATCH[3]}
        if [[ $line =~ ^(/[A-Za-bd-jl-zA-BD-JL-Z](:[A-Za-z]+)?[[:space:]]+)*/[Cc][[:space:]]*(.*)$ ]]; then
            line=${BASH_REMATCH[3]}
            # cmd takes off the outer quotes, except of one quoted program name.
            if [[ $line == \"* && ! $line =~ ^\"[^\"\&\<\>\(\)@^\|]*[[:space:]][^\"\&\<\>\(\)@^\|]*\"[[:space:]]*$ ]]; then
                line=${line#\"}
                [[ $line == *\"* ]] && line=${line%\"*}${line##*\"}
            fi
        else
            # `cmd`, `cmd /k …`: an interactive one.
            local -a args; read -ra args <<<"$line"
            __fw_wine_run "$utf8" cmd "${args[@]}"
            return
        fi
    fi
    FAVOR_CMDLINE=$line __fw_wine_run "$utf8" cmd /d /c
}

__fw_wine_run() {
    local utf8=$1; shift
    # The folder may be anywhere: Z: is the Linux root for this command.
    WINEPREFIX=$__fw_prefix WINEDEBUG=${WINEDEBUG:--all} FAVOR_OEM_UTF8=$utf8 FAVOR_UNIX_DRIVE=1 "$__fw_wine" "$@"
}

# Commands of PowerShell: they run in the PowerShell of this tab, which keeps its variables and
# functions; the folder and exported variables are shared both ways.
__fw_ps() {
    local rc state=$XDG_RUNTIME_DIR/favor-ps/$$/state
    "$__fw_client" run $$ "${__fw_parts[$1]}"; rc=$?
    [[ $BASH_SUBSHELL == 0 && -s $state && -O $state && -O ${state%/*} && ! -L ${state%/*} ]] && . "$state"
    return $rc
}

# Keys pressed during a PowerShell command go to the next prompts, a line to each. Once bash waits
# for input (a moment after the prompt command) the terminal is asked for its state (\e[5n); its
# answer (\e[0n) is bound to __fw_answer.
__fw_prompt() {
    [[ -z $__fw_typed ]] || ( { sleep 0.06; printf '\e[5n' >/dev/tty; } & )
}
__fw_answer() {
    local line=${__fw_typed%%[$'\r\n']*}
    if [[ $line == "$__fw_typed" ]]; then __fw_typed="" ; bind '"\C-x\C-f4": redraw-current-line'
    else __fw_typed=${__fw_typed:${#line}+1}; bind '"\C-x\C-f4": "\C-m"'
    fi
    READLINE_LINE=${READLINE_LINE:0:READLINE_POINT}${line//[[:cntrl:]]/}${READLINE_LINE:READLINE_POINT}
    READLINE_POINT=${#READLINE_LINE}
}

# `powershell …`, `pwsh …`: a separate one, as Windows starts it. Quotes group words, `$_` and
# `C:\dir` stay as they are typed.
__fw_pwsh() {
    local program
    __fw_words "${__fw_parts[$1]}"
    program=${__fw_args[0],,}
    __fw_wine_run 1 "${program%.exe}.exe" "${__fw_args[@]:1}"
}

# Splits $1 into words, fills __fw_args.
__fw_words() {
    local s=$1 word="" have="" q
    __fw_args=()
    while [[ -n $s ]]; do
        case $s in
            [[:space:]]*) [[ -n $have ]] && __fw_args+=("$word"); word="" have="" s=${s:1} ;;
            \'*) q=${s:1}; q=${q%%\'*}; word+=$q have=1 s=${s:${#q}+2} ;;
            \"*)
                s=${s:1} have=1
                while [[ -n $s && $s != \"* ]]; do
                    if [[ $s == \\\"* ]]; then word+=\" s=${s:2}; else word+=${s:0:1} s=${s:1}; fi
                done
                s=${s:1} ;;
            *) word+=${s:0:1} have=1 s=${s:1} ;;
        esac
    done
    [[ -n $have ]] && __fw_args+=("$word")
}

# `cd C:\Users`, `D:`: the same place in Linux names, letters in any case.
__fw_cd() {
    local p=${__fw_parts[$1]} at part next
    p=${p#"${p%%[![:space:]]*}"}; p=${p%"${p##*[![:space:]]}"}
    [[ $p =~ ^([Cc][Hh][Dd][Ii][Rr]|[Cc][Dd])[[:space:]]*(/[Dd][[:space:]]+)?(.*)$ ]] && p=${BASH_REMATCH[3]}
    p=${p//\"/}
    __fw_linux_path "$p" && builtin cd -- "$REPLY"
}

__fw_linux_path() {
    local p=${1//\\//} drive part at
    if [[ $p =~ ^([A-Za-z]):(.*)$ ]]; then drive=${BASH_REMATCH[1],,} p=${BASH_REMATCH[2]}; else drive=c; fi
    at=$(readlink -f -- "$__fw_prefix/dosdevices/$drive:" 2>/dev/null)
    if [[ -z $at || ! -d $at ]]; then printf '%s\n' "$drive:: No such drive" >&2; return 1; fi
    while [[ -n $p ]]; do
        p=${p#"${p%%[!/]*}"}; part=${p%%/*}; p=${p#"$part"}
        [[ -n $part ]] || continue
        if [[ ! -e $at/$part ]]; then
            local f
            for f in "$at"/* "$at"/.*; do [[ ${f##*/} != "$part" && ${f##*/} == [!.]* && ${f##*/} != "" ]] || continue
                local a=${f##*/}; if [[ ${a,,} == "${part,,}" ]]; then part=$a; break; fi
            done
        fi
        at+=/$part
    done
    REPLY=$at
}

# Inside of loops, functions and sourced scripts bash looks for the command itself.
if [[ -z ${FAVOR_WINDOWS_TEST:-} ]]; then
    declare -F command_not_found_handle >/dev/null && eval "__fw_not_found() $(declare -f command_not_found_handle | tail -n +2)"
    command_not_found_handle() {
        local a name=${1,,}
        name=${name%.exe}
        if [[ -n $__fw_cmd_on && -n ${__fw_cmds[$name]:-} ]]; then
            __fw_parts=("$1"); shift
            for a in "$@"; do
                [[ -z $a || $a == *[[:space:]\&\|\<\>\^]* ]] && a=\"$a\"
                __fw_parts[0]+=" $a"
            done
            __fw_cmd 0
        elif declare -F __fw_not_found >/dev/null; then __fw_not_found "$@"
        else printf 'bash: %s: command not found\n' "$1" >&2; return 127
        fi
    }
fi

# --- Enter -------------------------------------------------------------------------------------

# The line of the prompt shows what was typed again, not the call bash got.
__fw_echo() {
    local prompt=${PS1@P} plain cols=${COLUMNS:-80} rows line=${__fw_line//$'\n'/$'\n'}
    prompt=${prompt//[$'\x01\x02']/}
    plain=${prompt##*$'\n'}
    while [[ $plain =~ $'\e'\[[0-9\;?]*[A-Za-z] ]]; do plain=${plain/"${BASH_REMATCH[0]}"/}; done
    rows=$(((${#plain} + ${#__fw_call} - 1) / cols + 1))
    printf '\r\e[%dA\e[J%s%s\n\e[?2026l' "$rows" "${prompt##*$'\n'}" "$line"
}
__fw_call=' eval "$__fw"'

__fw_enter() {
    __fw_next accept-line
    # `read -e` of a function or a sourced script asks for something else than a command.
    ((${#FUNCNAME[@]} == 1)) || return 0
    # A command that goes on over several lines (PS2) is bash's.
    if [[ -v __fw_more ]]; then unset __fw_more; return 0; fi
    [[ -n $READLINE_LINE ]] || return 0
    __fw_plan "$READLINE_LINE"
    case $? in
        0)
            [[ $READLINE_LINE == ' '* ]] || history -s -- "$READLINE_LINE"
            [[ ${HISTIGNORE:-} == *'$__fw"'* ]] || HISTIGNORE="${HISTIGNORE:+$HISTIGNORE:}*eval \"\$__fw\""
            __fw_line=$READLINE_LINE
            __fw="__fw_echo; $__fw_run"
            READLINE_LINE=$__fw_call READLINE_POINT=${#__fw_call}
            # One picture for the terminal: from here to the typed line shown again.
            printf '\e[?2026h' ;;
        2)
            READLINE_LINE+=$'\n' READLINE_POINT=${#READLINE_LINE}
            __fw_next "" ;;
    esac
    return 0
}

# What the second half of Enter does: takes the line, or nothing when it goes on.
__fw_next() {
    [[ $1 == "$__fw_bound" ]] && return
    __fw_bound=$1
    if [[ -n $1 ]]; then bind "\"\\C-x\\C-f2\": $1"; else bind '"\C-x\C-f2": redraw-current-line'; fi
}
__fw_bound=-

# Names for Tab, one cmdlet a line.
__fw_list=${FAVOR_CMDLETS:-/usr/share/favoros/bash/cmdlets.txt}
__fw_known() {
    if [[ -z ${__fw_names+x} ]]; then
        __fw_names=$'\n'; [[ -r $__fw_list ]] && __fw_names+=$(<"$__fw_list")$'\n'
        __fw_names_l=${__fw_names,,}
    fi
    [[ $__fw_names_l == *$'\n'"${1,,}"$'\n'* ]]
}
__fw_tab() {
    COMPREPLY=()
    [[ $2 == [A-Za-z]*-* ]] || return 0
    __fw_known x
    local IFS=$'\n' n want=${2,,}
    for n in $__fw_names; do [[ ${n,,} == "$want"* ]] && COMPREPLY+=("$n"); done
}

# Looks again at what is installed (tests set the switches themselves).
__fw_ps_on="" __fw_cmd_on=""
# The folder of the session has to be private: no PowerShell without XDG_RUNTIME_DIR.
[[ -f $__fw_pwsh && -x $__fw_client && -x $__fw_wine && -n ${XDG_RUNTIME_DIR:-} ]] && __fw_ps_on=1
[[ -x $__fw_wine ]] && __fw_cmd_on=1

if [[ $- == *i* && -z ${FAVOR_WINDOWS_TEST:-} ]]; then
    # Shown before the second line of a command: tells __fw_enter that it goes on.
    PS2='${__fw_more:=}'"${PS2:-> }"
    for __fw_map in emacs vi-insert vi-command; do
        bind -m "$__fw_map" -x '"\C-x\C-f1": __fw_enter' 2>/dev/null
        bind -m "$__fw_map" '"\C-x\C-f2": accept-line' 2>/dev/null
        bind -m "$__fw_map" -x '"\C-x\C-f3": __fw_answer' 2>/dev/null
        bind -m "$__fw_map" '"\e[0n": "\C-x\C-f3\C-x\C-f4"' 2>/dev/null
        bind -m "$__fw_map" '"\C-m": "\C-x\C-f1\C-x\C-f2"' 2>/dev/null
        # What was typed while a program ran arrives with this one.
        bind -m "$__fw_map" '"\C-j": "\C-x\C-f1\C-x\C-f2"' 2>/dev/null
    done
    unset __fw_map
    [[ -n $__fw_ps_on ]] && PROMPT_COMMAND=(__fw_prompt "${PROMPT_COMMAND[@]}")
    [[ -n $__fw_ps_on ]] && complete -I -o bashdefault -o default -F __fw_tab
fi
