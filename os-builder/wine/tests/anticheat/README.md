# Dummies for the anti-cheat layer

No code of Easy Anti-Cheat or BattlEye. `nat.c` stands for the Windows library of a game, `blt.c` and `unix.c`
for the bridge and its Linux side, `launch.c` with `eac.rc` or `be.rc` for a launcher, `game.c` for the game.

Expected:

- without `easyanticheat_x64.so` beside the game: the library of the game is loaded;
- with it: the bridge, and its Linux code makes system calls directly;
- in the launcher itself: always the library of the game;
- the launcher of BattlEye: the game starts with the arguments of `BELauncher.ini` after its own.
