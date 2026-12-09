#!/bin/bash
# Запуск задания для Antigravity: tasks/run-agy.sh 01-comp-base
# Журнал: /tmp/claude-1000/agy/<задание>.log
set -u
T="$1"
cd "$(dirname "$0")/.." || exit 1
mkdir -p /tmp/claude-1000/agy
# Laptop: cargo through a shim (no --workspace, -j 4, low CPU/IO priority).
export PATH="$HOME/wili/agy-shim:$PATH"
"$HOME/.local/bin/agy" -p "Выполни задание из файла tasks/$T.md, строго соблюдая правила tasks/README.md. Прочитай оба файла полностью перед началом. Если в задании есть раздел «Замечания проверки» — исправь всё, что там перечислено. В конце допиши раздел «Отчёт исполнителя» в файл задания. ВАЖНО про команды: для просмотра каталогов и файлов используй только встроенные инструменты (list_dir, find_by_name, grep_search, view_file), а не оболочку. В оболочке разрешены только одиночные простые команды без конвейеров, перенаправлений, «;» и «&&»: cargo build/check/test/clippy только с --offline и -p <пакет> (НИКОГДА --workspace: полный прогон делает проверяющий на сборочном ПК), ls, cat, head, tail, wc, diff. Любая другая команда будет отклонена и прервёт работу." \
  --add-dir "$(cd .. && pwd)/ref" --add-dir "$HOME/.cargo/registry/src" --mode accept-edits --sandbox \
  --settings '{"permissions":{"allow":["command(ls)","command(cat)","command(grep)","command(find)","command(head)","command(tail)","command(wc)","command(diff)","command(cargo)"]}}' --print-timeout 90m --output-format stream-json 2>&1 | tee "/tmp/claude-1000/agy/$T.log"
echo "=== $T: готово ==="
