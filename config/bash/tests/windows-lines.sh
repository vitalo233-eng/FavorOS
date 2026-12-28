#!/bin/bash
# Whose is a typed line: tests of config/bash/favor-windows.bash. No PowerShell and no Wine needed.
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
export FAVOR_WINDOWS_TEST=1 FAVOR_CMDLETS=$here/../cmdlets.txt
. "$here/../favor-windows.bash"
__fw_ps_on=1 __fw_cmd_on=1
# The Linux commands of the test, whatever this computer has.
__fw_has() {
    case " alias awk bash builtin cat cd clear command cp curl date dir docker echo eval exec exit export false fc find gcc getfacl \
 git grep head history if for while case function in do done then fi select time until { } [[ ! jq kill less ln ls make man mkdir more mv nano \
 ping ps pwd python3 read rm rmdir sed set seq sleep sort ssh start-stop-daemon stat sudo tail tar tee test tr true type unset \
 update-grub vim wc which who xargs yes apt-get add-apt-repository systemctl ./run.sh ls-files cls " in *" $1 "*) return 0 ;; esac
    return 1
}
bad=0 count=0
# line, what bash gets ("=" for the line itself), then the Windows parts
t() {
    local line=$1 want=$2 got st; shift 2
    ((count++))
    __fw_plan "$line"; st=$?
    case $st in 0) got=$__fw_run ;; 1) got="=" ;; 2) got="..." ;; esac
    if [[ $got != "$want" ]]; then
        printf 'FAIL: %q\n  want %s\n  got  %s\n' "$line" "$want" "$got"; ((bad++)); return
    fi
    [[ $st == 0 ]] || return
    local i=0 p
    for p in "$@"; do
        if [[ ${__fw_parts[i]} != "$p" ]]; then printf 'FAIL: %q\n  part %d want [%s]\n  part %d got  [%s]\n' "$line" $i "$p" $i "${__fw_parts[i]}"; ((bad++)); fi
        ((i++))
    done
    ((i == ${#__fw_parts[@]})) || { printf 'FAIL: %q\n  %d parts, want %d\n' "$line" ${#__fw_parts[@]} $i; ((bad++)); }
}
EDITOR=nano x_linux=1 file=/etc/passwd arr=(1 2)

# --- Linux stays Linux ---
while IFS= read -r l; do [[ -z $l ]] || t "$l" "="; done <<'LINES'
ls -la
ls | sort -k2 | head -3
cat /etc/passwd | grep -v root && echo ok || echo no
echo "Get-Process | Where-Object { $_.CPU }"
echo Get-Process
grep Get-Item file.txt | sort
man Get-Process
git commit -m "Get-Process; $x = 5"
git log --oneline | grep 'Get-Item'
$EDITOR file.txt
$file
${EDITOR} a
FOO=1 make -j4
x=5
x=$(date)
arr[1]=5
for f in *.txt; do echo "$f"; done
for ((i=0; i<3; i++)); do echo $i; done
while true; do sleep 1; done
while read -r l; do echo "$l"; done < f
if [ -f x ]; then echo y; fi
if (true); then echo y; fi
if [[ -f x && $file == a ]]; then ls; fi
case $x in a) echo 1 ;; *) echo 2 ;; esac
select x in a b; do echo $x; done
[ -f x ] && echo y
[[ $file =~ ^a ]] && echo y
(cd /tmp && ls)
((x_linux++))
{ ls; pwd; }
function foo { ls; }
foo() { ls -la; }
start-stop-daemon --help
update-grub
apt-get install foo
add-apt-repository x
sudo apt-get update
curl -s https://example.com/a?b=1&c=2
curl https://example.com | tar xz
sort file.txt
dir
find . -name "*.txt" -exec rm {} \;
echo a\ b \| c
awk '{print $1; print $2}' f
sed -n '1,5p' f
echo $((5 + 3))
echo `date`
cat <<EOF
cat <<< "text"
ls 2>&1 | tee log
ls &> log &
make 2>/dev/null; echo $?
. ./env.sh
. ~/.bashrc
./run.sh a b
no-such-command
some-tool --flag
notacommand
docker run -it x cmd /c dir
echo C:\Windows
ls # Get-Process | x
"/usr/bin/some thing" a
'my prog' | cat
time ls
! grep x f
cd /tmp
cd ..
python3 -c 'print(1); print(2)'
export A=5
ssh host 'Get-Process | sort'
where-is-my-file
%1
ls | where-am-i
seq 1 10 | xargs -n1 echo
fc -l
kill %1
echo done
LINES

# --- PowerShell ---
t 'Get-Process' '__fw_ps 0' 'Get-Process'
t '  Get-Process -Name bash' '__fw_ps 0' '  Get-Process -Name bash'
t 'get-process' '__fw_ps 0' 'get-process'
t 'Get-Process | Where-Object { $_.CPU -gt 10 } | Sort-Object CPU -Descending' '__fw_ps 0' 'Get-Process | Where-Object { $_.CPU -gt 10 } | Sort-Object CPU -Descending'
t 'Get-Process | where { $_.CPU -gt 10; $_.Name } | select -First 5 | ft' '__fw_ps 0' 'Get-Process | where { $_.CPU -gt 10; $_.Name } | select -First 5 | ft'
t 'Get-Process | sort CPU -Descending | % { $_.Name }' '__fw_ps 0' 'Get-Process | sort CPU -Descending | % { $_.Name }'
t 'Get-Process | sort CPU' '__fw_ps 0' 'Get-Process | sort CPU'
t 'Get-Process | sort -k2' '__fw_ps 0 | sort -k2' 'Get-Process '
t '$a = 5' '__fw_ps 0' '$a = 5'
t '$a=5' '__fw_ps 0' '$a=5'
t '$a += Get-Date' '__fw_ps 0' '$a += Get-Date'
t '$x_linux = 7' '__fw_ps 0' '$x_linux = 7'
t '$a' '__fw_ps 0' '$a'
t '$a.Length' '__fw_ps 0' '$a.Length'
t '$a | Format-Table' '__fw_ps 0' '$a | Format-Table'
t '$env:PATH' '__fw_ps 0' '$env:PATH'
t '$env:FOO = "x; y"' '__fw_ps 0' '$env:FOO = "x; y"'
t '[math]::Pi' '__fw_ps 0' '[math]::Pi'
t '[System.IO.File]::ReadAllText("C:\a b.txt")' '__fw_ps 0' '[System.IO.File]::ReadAllText("C:\a b.txt")'
t '[int]$n = 5' '__fw_ps 0' '[int]$n = 5'
t '(Get-Date).Year' '__fw_ps 0' '(Get-Date).Year'
t '1..5 | ForEach-Object { $_ * 2 }' '__fw_ps 0' '1..5 | ForEach-Object { $_ * 2 }'
t '5 + 3' '__fw_ps 0' '5 + 3'
t '"a","b" | ForEach-Object { $_ }' '__fw_ps 0' '"a","b" | ForEach-Object { $_ }'
t "'a b' -replace 'a','c'" '__fw_ps 0' "'a b' -replace 'a','c'"
t '@{a=1; b=2}' '__fw_ps 0' '@{a=1; b=2}'
t 'if ($a -gt 3) { "big" } else { "small" }' '__fw_ps 0' 'if ($a -gt 3) { "big" } else { "small" }'
t 'foreach ($i in 1..3) { $i }' '__fw_ps 0' 'foreach ($i in 1..3) { $i }'
t 'for ($i = 0; $i -lt 3; $i++) { $i }' '__fw_ps 0' 'for ($i = 0; $i -lt 3; $i++) { $i }'
t 'function Sq($x) { $x * $x }' '__fw_ps 0' 'function Sq($x) { $x * $x }'
t 'function sq { param($x) $x }' '__fw_ps 0' 'function sq { param($x) $x }'
t 'filter odd { if ($_ % 2) { $_ } }' '__fw_ps 0' 'filter odd { if ($_ % 2) { $_ } }'
t 'function sq { echo $1; }' =
t 'function sq() { echo $1; }' =
t 'mine 7' =
__fw_user[mine]=1
t 'mine 7 | grep 4' '__fw_ps 0 | grep 4' 'mine 7 '
unset '__fw_user[mine]'
t 'Get-Process | ft; "done"' '__fw_ps 0' 'Get-Process | ft; "done"'
t 'ls; "done"' =
t 'time Get-Date | grep 2' 'time __fw_ps 0 | grep 2' 'Get-Date '
t 'time -p ver' 'time -p __fw_cmd 0' 'ver'
t '! ver' '! __fw_cmd 0' 'ver'
t 'time ls | wc' =
t 'time' =
t 'throw "x"' '__fw_ps 0' 'throw "x"'
t '"n=$nosuch"' '__fw_ps 0' '"n=$nosuch"'
t '"$HOME/bin/run"' =
t '"$HOME/bin/run" x' =
t '"plain words"' =
t 'function Get-Two { 2 }' '__fw_ps 0' 'function Get-Two { 2 }'
t 'try { Get-Item x } catch { "no" }' '__fw_ps 0' 'try { Get-Item x } catch { "no" }'
t './build.ps1 -Fast' '__fw_ps 0' './build.ps1 -Fast'
t '& "C:\Program Files\a.exe" /x' '__fw_ps 0' '& "C:\Program Files\a.exe" /x'
t 'gci | sls txt' '__fw_ps 0' 'gci | sls txt'
t 'Get-Content C:\dir\' '__fw_ps 0' 'Get-Content C:\dir\'
t 'Get-ChildItem "C:\dir\" | Select-Object Name' '__fw_ps 0' 'Get-ChildItem "C:\dir\" | Select-Object Name'
t 'Get-Process; Get-Service' '__fw_ps 0' 'Get-Process; Get-Service'
t '$a = 5; $a + 1' '__fw_ps 0' '$a = 5; $a + 1'
t '$l = ls | Select-String a' '__fw_ps 0' '$l = ls | Select-String a'
t 'Get-Process > p.txt' '__fw_ps 0' 'Get-Process > p.txt'
t 'Get-Process 2>&1 | Out-Null' '__fw_ps 0' 'Get-Process 2>&1 | Out-Null'
t 'Install-Package-Thing' '='
t 'pwsh -c "$_"' '__fw_pwsh 0 ' 'pwsh -c "$_"'

# --- Mixed ---
t 'Get-Process | grep fire' '__fw_ps 0 | grep fire' 'Get-Process '
t 'ls | Select-String txt' 'ls |__fw_ps 0' ' Select-String txt'
t 'ls | Select-String txt | wc -l' 'ls |__fw_ps 0 | wc -l' ' Select-String txt '
t 'cat f | ConvertFrom-Json | Select-Object name | tee out' 'cat f |__fw_ps 0 | tee out' ' ConvertFrom-Json | Select-Object name '
t 'ls -la; Get-Date' 'ls -la;__fw_ps 0' ' Get-Date'
t 'Get-Date && ls' '__fw_ps 0 && ls' 'Get-Date '
t 'Get-Date; ls | grep a' '__fw_ps 0 ; ls | grep a' 'Get-Date'
t 'Get-Date; Get-Process | grep a' '__fw_ps 0 ;__fw_ps 1 | grep a' 'Get-Date' ' Get-Process '
t 'ipconfig | grep IPv4' '__fw_cmd 0 | grep IPv4' 'ipconfig '
t 'ls | findstr /i txt | Select-String a' 'ls |__fw_cmd 0 |__fw_ps 1' ' findstr /i txt ' ' Select-String a'

# --- cmd ---
t 'ipconfig /all' '__fw_cmd 0' 'ipconfig /all'
t 'ver' '__fw_cmd 0' 'ver'
t 'copy "C:\a b\x.txt" C:\t\ /y' '__fw_cmd 0' 'copy "C:\a b\x.txt" C:\t\ /y'
t 'tasklist /fi "imagename eq a.exe" 2>nul' '__fw_cmd 0' 'tasklist /fi "imagename eq a.exe" 2>nul'
t 'cmd /c dir C:\ & ver' '__fw_cmd 0' 'cmd /c dir C:\ & ver'
t 'tasklist | findstr exe' '__fw_cmd 0' 'tasklist | findstr exe'
t 'ver && ls' '__fw_cmd 0 && ls' 'ver '
t 'cmd' '__fw_cmd 0' 'cmd'
t 'IPCONFIG.EXE' '__fw_cmd 0' 'IPCONFIG.EXE'
t 'cls' '='
t 'cd C:\Users' '__fw_cd 0 ' 'cd C:\Users'
t 'cd /d "D:\My Games"' '__fw_cd 0 ' 'cd /d "D:\My Games"'
t 'D:' '__fw_cd 0 ' 'D:'
t '"a" | cat' '='
t 'cd "C:"' '__fw_cd 0 ' 'cd "C:"'
t 'cd C:\ && ls' '__fw_cd 0 && ls' 'cd C:\ '

# --- Not finished yet ---
t 'Get-Process |' '...'
t 'Get-ChildItem | ForEach-Object {' '...'
t 'if ($a) {' '...'
t '$s = "abc' '...'
t 'Get-Item `' '...'
t $'Get-ChildItem | ForEach-Object {\n $_.Name\n}' '__fw_ps 0' $'Get-ChildItem | ForEach-Object {\n $_.Name\n}'
t 'echo "abc' '='
t 'ls |' '='

# Without PowerShell its lines are bash's, and cmd still works.
__fw_ps_on=""
t 'Get-Process' '='
t 'ver' '__fw_cmd 0' 'ver'
__fw_ps_on=1 __fw_cmd_on=""
t 'ver' '='

# Words of `powershell …`.
w() { ((count++)); __fw_words "$1"; shift; [[ "${__fw_args[*]@Q}" == "${*@Q}" ]] || { printf 'FAIL words: %s\n' "${__fw_args[*]@Q}"; ((bad++)); }; }
w 'pwsh -c "$_ C:\dir\" x' pwsh -c '$_ C:\dir" x'
w 'powershell -File  "a b.ps1" '"'x \"y'" powershell -File 'a b.ps1' 'x "y'
w 'pwsh -c "say \"hi\"" ""' pwsh -c 'say "hi"' ''

printf '%d lines, %d wrong\n' "$count" "$bad"
((bad == 0))
