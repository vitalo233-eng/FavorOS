# Xodus for FavorOS

Upstream: https://github.com/xodus-gaming/xodus (GPL-3.0), base commit 1478320.
`patches/` are applied on top of it before building `xodus-service` and `xodus-cli`.

- 0001: Xbox Live identity for xgameruntime over xodus.sock
  (XBL_USER_REQUEST = profile, XBL_TOKEN_REQUEST = XSTS token for a URL),
  and `xodus-cli run` marks the launch as licensed only after
  licensing.mp.microsoft.com issued the content license.
- 0005: Connected Storage cloud saves (SAVE_SYNC_REQUEST): download,
  conflict detection and upload for Windows.Gaming.XboxLive.Storage.
- 0006: `xodus-cli run` passes licensed optional packages (DLC) installed
  next to an EAppx game to Wine (FAVOR_OPTIONAL_PACKAGES).
- 0007: xodus-service drops its cached tokens when another account is signed
  in (FavorOS account picker, `xodus-cli login`).
- 0008: `xodus-cli run` passes licensed GDK add-ons (MicrosoftGame.config
  naming the game as main package or allowed product) to xgameruntime.
- 0009: `xodus-cli streaming` exits with failure when the content license is
  refused or the download cannot start, so the install is reported as failed.
- 0025: the sign-in window is Favor Browser over a pair of pipes, one for all
  programs; the finished sign-in is taken from any page of login.live.com.
  `xodus-cli login` prints "signed in"; failures go to
  ~/.local/state/favor/xbox-login.log.
- 0001 also makes the xodus-cli login window optional (`webview` feature,
  WebKitGTK). FavorOS builds without it and with `xodus/key-chain-file`
  (secrets in ~/.xodus-keyring.ron, no Secret Service on FavorOS):
  `cargo build --release -p xodus-cli -p xodus-service --no-default-features --features xodus/key-chain-file`

Build and stage for the OS image with `os-builder/build-xodus.sh` (outputs to
`build/xodus/{xodus-service,xodus-cli}`, packed into `/usr/libexec/favoros/` by
`os-builder/build-image.sh` and started per desktop session by `favor-init`).
