Standalone native mod that shows the pause menu's Exit Game and quits the title in the supported build.

## What's changed in v0.1.1

- Hooks are now installed by a worker thread instead of inside the loader
  notification callback, which Microsoft warns against calling other modules from.
- Memory-protection restore and instruction-cache flush failures are now checked
  instead of ignored, with the original bytes put back on failure.

## Install

1. Download `larp_exit_game.dll` below.
2. Copy it into the `mods` folder of the runner you use:
   `<runner>\mods\larp_exit_game.dll`
   (for example beside `vodka.exe`). Create `mods` if it does not exist.
3. Start the game as usual.

To remove it, delete the DLL from `mods`.

Works with any runner that loads mod DLLs into the game process (VODKA, LarpCity,
Kelvaroq and others); the mod changes the title's own code in memory, not the runner.

`LARP_EXIT_GAME=0` leaves both the item and the quit path to the title.

## Verify the download

Each release ships `larp_exit_game.dll.sha256` beside the DLL. In PowerShell (Terminal):

```powershell
$expected = (Get-Content .\larp_exit_game.dll.sha256).Split()[0]
(Get-FileHash .\larp_exit_game.dll -Algorithm SHA256).Hash.ToLower() -eq $expected
```

`True` means the file is intact. To compare by eye:

```powershell
Get-FileHash .\larp_exit_game.dll -Algorithm SHA256
```

In cmd.exe: `certutil -hashfile larp_exit_game.dll SHA256`

In Git Bash or WSL with `sha256sum`: `sha256sum -c larp_exit_game.dll.sha256`

The DLL is unsigned, so Windows SmartScreen may warn; the hash is the check.

## Credits

Exit Game implementation by [Geofferey](https://github.com/Geofferey), as contributed in
[skuza-oss/vodka#2857](https://github.com/skuza-oss/vodka/pull/2857), ported from
ReVIctory, which ported the quit path from gamingwithhomie/larp#613.

## Notes

- Only the supported original title build is patched: the vtable slot, the enter function's
  prologue and the pause menu call are all checked before anything is written, and any
  other build is refused.
- Local and in-memory only: nothing is written to the game files.
- Ending the title goes through the window close path when the runner handles it, so the
  runner can suspend the title and drain saves; otherwise the process is terminated.
- Use at your own risk.
