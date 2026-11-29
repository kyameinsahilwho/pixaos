PixaCast @VERSION@ (portable) - cast this Windows laptop's screen to a PixaPlay projector running PixaOS
https://github.com/kyameinsahilwho/pixaos

What is in this folder
  PixaCast.exe              the app (one small window)
  WebView2Loader.dll        loads the Windows WebView2 runtime that draws the window
  resources\pixacast.exe    the sender it runs while casting. Keep the resources folder next to PixaCast.exe.

What you need
  - Windows 10 or 11 (64-bit) with the WebView2 runtime (already on Windows 11; on Windows 10 it comes with
    Microsoft Edge, or use the installer instead, which fetches it when it is missing).
  - A GPU with a hardware H.264 encoder. The sender prefers Intel Quick Sync; only Intel was tested.
  - A Zebronics PixaPlay 72 Plus running PixaOS, with the PixaCast receiver.

How to use it
  1. Unzip the folder anywhere and start PixaCast.exe. Nothing is installed; settings are kept in
     %APPDATA%\com.pixaos.pixacast\prefs.json.
  2. Turn on the laptop hotspot with the switch in the window. If the projector is not found, the window shows
     the hotspot name and password: join that network from the PixaPlay's Wi-Fi settings.
  3. When the projector shows up, press Cast screen. Ctrl+Alt+P (or Ctrl+Alt+Shift+P when another app holds
     Ctrl+Alt+P) starts or stops casting from any app.

Windows SmartScreen may warn the first time because the files are not code-signed: choose More info, then Run anyway.

To remove it, delete the folder (and %APPDATA%\com.pixaos.pixacast if you want the settings gone too).
