# Enable the Online pause hint

The Windows mod registers its **LARP ONLINE** pause hint with Larp. The host draws it beside **LARP SETTINGS** and handles the opening press only while the pause hint is visible.

Use a Larp host build with the `LarpRegisterOnlinePauseHintV2` and `LarpSetOverlayInputCapture` exports. Install the mod, pause the game, and press **O** or click the right stick when that control appears in the hint. The Online menu uses the same controller input Larp reads for its own menus. Older host builds can still join using the configured server or the [command helper](PLAYING.md#send-commands-from-powershell).

## Build the compatible host from source

The host patch in this package applies to the local Larp build that already has the settings pause hint and overlay input capture. The stock Larp 1.3.0 tag lacks those prerequisites.

1. Open PowerShell in your compatible Larp source checkout.
2. Replace the example path below with the path to `tools\larp-online-pause-hint.patch` in your extracted playtest package.
3. Check the patch, apply it, and build the Windows host.

   ```powershell
   $patch = 'C:\path\to\playtest\tools\larp-online-pause-hint.patch'
   git apply --check $patch
   git apply $patch
   cargo build --locked --release -p larp --bin larp
   ```

4. Close the game. Back up your host's `bin\larp.exe` and replace it with `target\release\larp.exe` from the build. Launch Larp and check for **LARP ONLINE** on the pause screen.

If the patch check fails, verify that your Larp checkout has both the settings pause hint and overlay input capture. Each step depends on the previous command succeeding.
