# Clean-machine checks for Nexus AI Desktop

Nothing here has been run. Tick a box only for a result you saw yourself, and
write "not run" beside anything you could not do. A snapshot records what was on
the machine; it does not pass or fail a step. Release and daily installation
stay blocked until these checks pass.

## Rules

- Use a disposable Windows x64 VM or spare PC that you may wipe. Never run
  these steps on a PC that holds your Nexus AI data.
- Stay signed out. Never press **Continue with Google**, and type no account,
  key or password. The project folder in this kit is made up.
- The machine has no Node, Docker, Ollama, developer tools or source checkout.
- Signed-in checks (chat, upload, attendance) are separate work with their own
  approval. Nothing below covers them.
- `KIT-RECORD.json` says what the kit holds. In a `synthetic` package, a local
  test build, sign-in does not work. A `personal` package, a personal build,
  carries the owner's public Firebase web configuration, is unsigned and is not
  for distribution. No check here covers sign-in, with either kind.

## Before you start

1. Take a VM snapshot, or note how you will reset the machine.
2. Use an account whose user folder name is 34 characters or fewer.
3. Set the screen to at least 1280x1000.
4. Copy the kit to `C:\NexusKit`. Open Windows PowerShell there and check it:

```powershell
Get-Content .\KIT-SHA256SUMS | ForEach-Object {
  $hash, $file = $_ -split '  ', 2
  if ((Get-FileHash -LiteralPath $file).Hash -ne $hash) { "DIFFERENT: $file" }
}
```

   Expect no output. Stop if a file differs.
5. Make a working copy of the project folder, so the kit stays as it was:

```powershell
New-Item -ItemType Directory -Path C:\NexusKit\run | Out-Null
Copy-Item -LiteralPath C:\NexusKit\project -Destination C:\NexusKit\run\project -Recurse
```

6. Put a marker file in each data folder, so there is something to lose:

```powershell
$folders = "$env:APPDATA\nexus-ai-desktop\attendance", "$env:APPDATA\com.nexusai.desktop",
  "$env:LOCALAPPDATA\com.nexusai.desktop", "$env:LOCALAPPDATA\Nexus AI\Sessions",
  "$env:LOCALAPPDATA\Nexus AI\Vectors", "$env:LOCALAPPDATA\Nexus AI\Cookbook",
  "$env:LOCALAPPDATA\Nexus AI\Agent"
foreach ($folder in $folders) {
  New-Item -ItemType Directory -Path $folder -Force | Out-Null
  Set-Content -LiteralPath "$folder\kit-marker.txt" -Value 'synthetic marker'
}
```

- [ ] Kit hashes match. Windows version and account noted.

## Taking snapshots

Close the app unless the step says it must be running. Run from `C:\NexusKit`:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\check-install.ps1 `
  -Inventory .\release\payload-inventory.json -Snapshot 01-before `
  -ConfigFolder C:\NexusKit\run\project
```

- Use `.\earlier\payload-inventory.json` while the earlier version is installed.
- Every `-Snapshot` name is new; the script refuses to overwrite one.
- `-CompareWith <name>` compares the install folder, the data folders and the
  configuration files with an earlier snapshot.
- Give the same `-ConfigFolder` every time. `configuration` reads `present` only
  when the folder holds `backend\gateway\.env`, `backend\services\auth\.env` and
  `backend\services\agent\.env`. Without them, without the option, or compared
  with a snapshot of another folder path, it reads `unverified`.
- `port-8001` to `port-8007` are judged one by one. `match` means the installed
  app listens on both `127.0.0.1` and `::1` and nothing else listens on that
  port. `mismatch` means another program, an address beyond loopback, or only one
  of the two loopbacks. `unverified` means the listeners or their owner could not
  be read. `absent` means nothing listens.
- Results read `match`, `mismatch`, `present`, `absent` or `unverified`. Read
  them against what the step expects. `unverified` is not a pass.
- The script looks only at `127.0.0.1:8003/api`, and only when the listener
  there is the installed agent.

Exit codes of the setups: 0 done, 1 cancelled by you, 2 Nexus or another setup
is running, 3 refused before changing anything, 4 the update or removal failed.
To see one:

```powershell
(Start-Process .\release\Nexus-AI-Setup.exe -Wait -PassThru).ExitCode
(Start-Process .\release\Nexus-AI-Setup.exe -ArgumentList '/S' -Wait -PassThru).ExitCode
```

The uninstaller only returns its own code when it runs in place. `_?=` must come
last and have no quotes; it leaves `uninstall.exe` behind, which the next setup
clears:

```powershell
$d = "$env:LOCALAPPDATA\Programs\Nexus AI Desktop"
(Start-Process "$d\uninstall.exe" -ArgumentList '/S', "_?=$d" -Wait -PassThru).ExitCode
```

## 1. Offline first run (WebView2 present)

Disconnect the network first.

1. Snapshot `01-before`. Expect `installed-files absent`, `node-on-path absent`,
   `docker-on-path absent`, and `port-8001` to `port-8007` `absent`.
2. Run `release\Nexus-AI-Setup.exe`. The setups are unsigned: if SmartScreen
   warns, choose **More info**, then **Run anyway**, only after step 4 above
   passed. Time the install.
3. Snapshot `01-installed`. Expect `match` for `installed-files`,
   `installed-file-list-digest`, all `registered-*` checks and both shortcuts
   (tick the desktop shortcut on the last page), and `setup-leftovers absent`.
4. Start **Nexus AI Desktop** from the Start menu. Expect the screen "Services
   are not running". Choose `C:\NexusKit\run\project`, then **Start services**.
   Expect the sign-in screen. Time it.
5. Repeat the install on a reset machine with `/S`. Expect exit 0, both
   shortcuts created and nothing launched.

- [ ] Interactive install, hashes and registration
- [ ] `/S` install
- [ ] App reaches the sign-in screen offline with the made-up project folder

### Smallest window

Set display scaling to 100%. With the sign-in screen open, drag a corner of the
window inwards until it stops: that is its minimum size, 960x640.
Never click **Continue with Google**.

1. Using the mouse wheel only, from the top and without pressing Tab, scroll
   down. The theme toggle, **Continue with Google** and **Stop agent** must each
   come fully into view, and you must be able to scroll back to the top. Point at
   **Stop agent** without pressing it.
2. Then, separately, scroll to the top and press Tab repeatedly. Focus must reach
   the theme toggle, **Continue with Google** and **Stop agent**, each visible
   while focused. Do not press Enter or Space.
3. If a Stop failure alert appears at any time, make the window this small and
   check that the mouse wheel brings the whole message into view. Do not try to
   force a failure.

- [ ] Mouse wheel reaches every control at 960x640
- [ ] Tab reaches every control at 960x640

## 2. Start, Stop and exit

1. On the sign-in screen take snapshot `02-running`. Expect each of
   `port-8001` to `port-8007` `match`.
2. Press **Stop agent**. Expect the "Services are not running" screen. Take
   `02-stopped`: expect `port-8003 absent`, and the other six ports still
   `match` until exit.
3. Press **Start services**. Expect the sign-in screen again.
4. Close the window. Wait ten seconds, then take `02-exited`. Expect
   `port-8001` to `port-8007` `absent` and `app-or-agent-running absent`.

- [ ] Stop releases 8003; Start brings it back
- [ ] Exit releases every port and leaves no `node.exe`

## 3. Agent health

With the sign-in screen open, the snapshot's `agent-health` must be `match`: one
GET of `http://127.0.0.1:8003/api` without a credential returned 200 and "Hello
from Agent". The agent may take up to 120 seconds to start. Take another
snapshot after five minutes.

- [ ] Healthy after Start and still healthy five minutes later

## 4. Database unavailable

The project folder points MongoDB at `127.0.0.1:9`, where nothing listens.

- Expect the services to stay up and the sign-in screen to stay usable.
- This shows nothing about signing in or about signed-in requests.

- [ ] App stays up for five minutes with no database

## 5. Unrelated folder and service key

1. Make an empty folder, choose it and press **Start services**. Expect a message
   naming the missing file or setting, and the folder still empty.
2. Make a second copy of `project`, delete its `.env`, choose it and start.
   Expect a new `.env` holding one `NEXUS_SERVICE_KEY` line.
3. Note its hash (`Get-FileHash`), close the app, open it and start again.
   Expect the same hash.

- [ ] Nothing written to an unrelated folder
- [ ] Key created once and then left alone

## 6. Spaces and Unicode folder

Copy `project` into a folder such as `C:\Nexus Kit Unicode <non-English letters>\project`
(use real accented or non-Latin letters), choose it and repeat sections 2 and 3.
If you can, repeat section 1 in a second account whose name has a space and a
non-English letter.

- [ ] Project folder with spaces and Unicode
- [ ] Account name with spaces and Unicode

## 7. Port conflicts

Do one port at a time, with the app closed. Hold the port in a second PowerShell
window (change 8001 to the port under test), then open the app and press
**Start services**:

```powershell
$held = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 8001)
$held.Start()
# ... check the app ...
$held.Stop()
```

For every port: the message must name the port, and the other program must keep
running and keep its port. Take a snapshot while the port is held: its `ports`
list shows the holder as `other`. Each case below names the port results to
expect; record the rest as seen. Then release the port, press **Start services**
again (or restart the app) and reach the sign-in screen. Record which of the two
was needed.

### Port 8001

Expect "Another program is using port 8001." and no sign-in screen. Auth and
chat serve both or neither, and the agent waits for chat.
Snapshot: `port-8001 mismatch`, `port-8002 absent`, `port-8003 absent`.

- [ ] Port 8001

### Port 8002

As for 8001, naming 8002.
Snapshot: `port-8002 mismatch`, `port-8001 absent`, `port-8003 absent`.

- [ ] Port 8002

### Port 8003

Expect a message naming 8003 and no sign-in screen. The message mentions an old
container; this machine has none.
Snapshot: `port-8003 mismatch`, the other six `match`.

- [ ] Port 8003

### Port 8004

Expect the sign-in screen anyway, with a warning naming 8004. It closes after
a few seconds, so watch for it. Then free the port, press **Stop agent**, press
**Start services**, and check in a snapshot that 8004 and 8006 are listening.
A Cookbook that fails after the start screen has closed shows no warning.
Snapshot while held: `port-8004 mismatch`, `port-8006 absent`, the other five
`match`.

- [ ] Port 8004

### Port 8005

Expect "Another program is using port 8005." and no sign-in screen. The agent
may still be listening on 8003.
Snapshot: `port-8005 mismatch`.

- [ ] Port 8005

### Port 8006

As for 8004, naming 8006.
Snapshot while held: `port-8006 mismatch`, `port-8004 absent`, the other five
`match`.

- [ ] Port 8006

### Port 8007

Expect a message naming 8007 and no sign-in screen. The agent waits for this
port's vector service.
Snapshot: `port-8007 mismatch`, `port-8003 absent`, the other five `match`.

- [ ] Port 8007

## 8. Data comparison around setup operations

Do this around every setup, repair, upgrade and uninstall below. Keep it apart
from normal use, which also writes to these folders.

1. Close the app. Take a snapshot, for example `09-repair-before`.
2. Run the one setup operation. Do not open the app.
3. Take `09-repair-after` with `-CompareWith 09-repair-before`.
4. Every `unchanged-since-baseline:` check for the data folders and
   `configuration` must be `match`. Only `installed` may differ, and only when
   the operation is meant to change files. Give the same `-ConfigFolder` to both
   snapshots.

- [ ] Data unchanged around install, repair, upgrade, uninstall and reinstall

## 9. Repair

1. Use the app once (start, stop, close), then run the release setup again.
   Expect exit 0, no refusal, and `installed-files match`.
2. Delete a few listed files from the install folder, for example one under
   `sidecar\agent\node_modules`. Run the setup again. Expect them back.

- [ ] Repair after normal use (nothing in the install folder was added by the app)
- [ ] Repair of missing files

## 10. Upgrade that removes a file, and downgrade refusal

The earlier package (version 1.0.0) has one file the release does not:
`removed-later.txt`.

1. On a reset machine install `earlier\Nexus-AI-Setup.exe`. Snapshot with the
   earlier inventory: `installed-files match`, version 1.0.0.
2. Run the release setup. Snapshot with the release inventory:
   `installed-files match`, so `removed-later.txt` is gone, version 1.0.1,
   `setup-leftovers absent`.
3. Run the earlier setup again, interactive and with `/S`. Expect exit 3 and a
   snapshot identical to step 2.

- [ ] Upgrade removes the stale file
- [ ] Downgrade refused, nothing changed

## 11. Refusal while the app is running (interactive and /S)

With the app open on the sign-in screen, try each of these. Expect exit 2, the
app still running and a snapshot identical to the one before.

| Operation | Interactive | `/S` |
|---|---|---|
| Release setup (repair) | [ ] | [ ] |
| Earlier setup | [ ] | [ ] |
| Upgrade (earlier version installed and running) | [ ] | [ ] |
| Uninstall (`/S` with `_?=`) | [ ] | [ ] |

Also start the app while a setup is copying files. Expect exit 2 and the
previous version intact, with every value of the uninstall registration
unchanged.

- [ ] App started during the copy

## 12. Two setups at once

Leave one setup open on its first page and start a second; then start the
uninstaller beside it. Expect exit 2 each time.

- [ ] Second setup refused
- [ ] Uninstaller refused beside a setup

## 13. Altered file list, foreign files, shortcuts and registration

Start from a good install each time; reset the machine or undo the change after.

1. Copy `install-manifest.txt` aside. Add a line, then try a line with `..`,
   then a repeated line. Each time the setup and the uninstaller must exit 3 and
   delete nothing.
2. Put `notes.txt` in the install folder. Repair and upgrade: exit 3 naming it.
   Uninstall: listed files go and `notes.txt` stays. Then setup: exit 3. Move
   the file away; setup succeeds.
3. Point the Start menu shortcut `Nexus AI Desktop` at `notepad.exe`. Repair and
   uninstall must leave it as it is. Repeat for the desktop shortcut.
4. With nothing installed, put any file in
   `%LOCALAPPDATA%\Programs\Nexus AI Desktop`: setup exits 3.
5. With nothing installed, create the uninstall key with another program's name,
   then run setup (exit 3), then delete the key:

```powershell
$entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Nexus AI Desktop'
New-Item -Path $entry | Out-Null
Set-ItemProperty -Path $entry -Name DisplayName -Value 'Another program'
```

6. Run the release setup with `/S /D=C:\NexusKit\elsewhere`. It must install to
   the fixed folder only.
7. Make `install-manifest.txt` in the install folder read-only and upgrade. It
   must succeed and leave no `.setup` folder.

- [ ] Altered file list refused (three edits)
- [ ] Added file blocks repair and upgrade and survives uninstall
- [ ] Foreign shortcuts left alone
- [ ] Foreign folder and foreign registration refused
- [ ] `/D=` ignored
- [ ] Read-only file list upgrades

## 14. Links and reparse points

Make a folder `C:\NexusKit\target` holding one file. For each place below, create
a junction to it, run the setup, and expect exit 3 with the target untouched.
Remove a junction with `cmd /c rmdir "<junction>"`, never with `Remove-Item`.

```powershell
New-Item -ItemType Junction -Path "$env:LOCALAPPDATA\Programs\Nexus AI Desktop.new" `
  -Target C:\NexusKit\target
```

Places: the install folder itself (nothing installed), the folders ending in
`.new`, `.old` and `.setup`, and a subfolder inside an installed copy (setup and
uninstaller).

- [ ] Each junction refused, target unchanged

## 15. Setup interrupted during the copy

Try on a first install and on an upgrade from the earlier version:

1. Start the setup and, while files are copying, end it in Task Manager. On a VM
   also try a hard reset.
2. Snapshot. Record whether a `.new` folder and a transaction record with
   `Phase` `extract` are present. If neither is there, you missed the window:
   mark the case not observed.
3. Expect the installed version, if there was one, to be unchanged and to start.
4. Run the release setup: exit 0. Run it once more: exit 0.
   `installed-files match`, `setup-leftovers absent`.

After a hard reset, compare hashes with particular care: recovery checks names
and the file list, not file contents. A repair with the same version is the
remedy for a short file.

Also: free so little disk space that the copy fails. Expect exit 4, no `.new`
and the installed version intact.

- [ ] Ended during the copy
- [ ] Power off during the copy
- [ ] Disk full during the copy

## 16. Setup interrupted between the two renames

These windows are too short to hit by hand, so build each state yourself. Label
the results "rebuilt by hand": they show what recovery does, not that a real
power cut leaves that state.

Prepare once: install the release, copy the install folder to
`C:\NexusKit\tree-release`, uninstall, then install the earlier version. Before
each case reset to this point. With the app closed:

```powershell
$d = "$env:LOCALAPPDATA\Programs\Nexus AI Desktop"
$key = 'HKCU:\Software\Nexus AI\Nexus AI Desktop\Setup'
Rename-Item -LiteralPath $d -NewName 'Nexus AI Desktop.old'
Copy-Item -LiteralPath C:\NexusKit\tree-release -Destination "$d.new" -Recurse
New-Item -ItemType Directory -Path "$d.setup" | Out-Null
Copy-Item -LiteralPath "$d.new\install-manifest.txt" -Destination "$d.setup\new.manifest"
Copy-Item -LiteralPath "$d.old\install-manifest.txt" -Destination "$d.setup\old.manifest"
New-Item -Path $key | Out-Null
Set-ItemProperty $key NewVersion '1.0.1'
Set-ItemProperty $key OldVersion '1.0.0'
Set-ItemProperty $key NewDigest (Get-FileHash -LiteralPath "$d.setup\new.manifest").Hash.ToLower()
Set-ItemProperty $key OldDigest (Get-FileHash -LiteralPath "$d.setup\old.manifest").Hash.ToLower()
Set-ItemProperty $key Phase 'swap'
```

Running the **earlier** setup afterwards shows which version recovery chose:

- **A. Between the renames** (as built above). Expect exit 0, version 1.0.0,
  no leftovers.
- **B. After the second rename.** Also run
  `Rename-Item -LiteralPath "$d.new" -NewName 'Nexus AI Desktop'`. Expect exit 3
  (recovery committed 1.0.1, then refused the downgrade), release hashes and
  registration, no leftovers.
- **C. As B, but delete a listed file from the new tree** (the main program in
  one try, a file under `sidecar\agent\node_modules` in another, then
  `uninstall.exe`). Expect exit 0 and 1.0.0 restored, with `DisplayVersion` and
  `ManifestSha256` of 1.0.0. Then the release setup upgrades (exit 0) and
  uninstall works.
- **D. As C, with the new registration already written** in part and in full
  (set `DisplayVersion` 1.0.1; then also `ManifestSha256` to the `NewDigest`).
  Same expectation as C.
- **E. Before the first rename:** skip the rename to `.old` and keep the other
  steps (copy `old.manifest` from the install folder). Expect exit 0, `.new`
  gone, 1.0.0.
- **F. No record:** leave a `.new` or `.old` folder with no `Setup` key, and
  separately a `Phase` of `other`, then a `.setup\new.manifest` of your own with no
  `Setup` key. Expect exit 3 and nothing changed.
- **G. Leftover after commit:** as B, then register 1.0.1 as a finished upgrade
  would and record the commit, in this order (recovery does not register again
  once `Phase` is `committed`):

  ```powershell
  $entry = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Nexus AI Desktop'
  Set-ItemProperty $entry DisplayVersion '1.0.1'
  Set-ItemProperty $entry ManifestSha256 (Get-ItemProperty $key).NewDigest
  Set-ItemProperty $key Phase 'committed'
  ```

  Hold a file of `.old` open:
  `$h = [IO.File]::Open("$d.old\sidecar\node\node.exe", 'Open', 'Read', 'None')`.
  The release setup exits 4 naming the folder. Then uninstall from Windows
  Settings: the install folder, both shortcuts and the uninstall key go, `.old`
  and the `Setup` record stay, and a snapshot shows `installed-files absent`,
  `registration absent` and `setup-leftovers present`. After `$h.Close()` the
  release setup exits 0, removes `.old` and installs 1.0.1.

Also hold a file of an installed copy open the same way (with `'Read'` sharing)
and upgrade: exit 4, previous version intact.

For a first install, rebuild B with nothing installed before (no `.old`, empty
`OldVersion` and `OldDigest`): a complete tree is registered; with a listed file
or `install-manifest.txt` missing, the next setup installs afresh.

- [ ] A  - [ ] B  - [ ] C  - [ ] D  - [ ] E  - [ ] F  - [ ] G
- [ ] File held open during upgrade
- [ ] First install cases

## 17. Uninstall

1. Uninstall from Windows Settings. Expect the install folder, both shortcuts
   and the uninstall key gone, and no `Run` value. The key
   `HKCU\Software\Nexus AI\Nexus AI Desktop` stays: it records the path.
2. Compare the data folders (section 8). Every marker file must still be there.
3. Repeat with `/S` and `_?=`.
4. End the uninstaller while it is removing files, then run it again, or run
   the setup. If only `uninstall.exe` is left, the setup clears it.

- [ ] Clean uninstall, data kept
- [ ] Silent uninstall
- [ ] Interrupted uninstall

## 18. Reinstall

After section 17, run the release setup again. Expect exit 0, `installed-files
match`, and the app offering the project folder you chose before. Time it.

- [ ] Reinstall keeps the settings

## 19. Long user folder name

In an account whose user folder name has 35 characters or more, setup must exit
3 before writing anything. With exactly 34 it succeeds and `installed-files` is
`match`.

- [ ] 35 refused
- [ ] 34 installs completely

## 20. Missing WebView2 (separate machine or snapshot, online)

Use a machine or VM snapshot without the WebView2 runtime.

1. Offline: the setup must exit 4 and leave no install folder and no change to
   an existing one.
2. Online: the setup installs WebView2 with the small Microsoft bootstrapper and
   then the app. Repeat sections 1 to 3 from the first launch.

- [ ] Offline failure changes nothing
- [ ] Online install

## Record

Keep the `snapshot-*.json` files, the exit codes, the install times and
screenshots of messages. They hold file names, hashes and paths of this test
machine. List every unticked box as not run or failed, with what you saw.

These checks cannot show that sign-in, chat, upload, attendance or any provider
works, or that the setups behave the same with a real project folder.
