# Changelog

What changed in each release of Anabolic, newest first. Anabolic carries
this file inside it: the first time a new version starts, it shows what is
new since the one before.

## 0.9.0 (2026-12-25)

Why did it stutter? A game's session is recorded from start to end, and
each stutter says what it was spent on; the session fits on a card to
share. Sound that dropped out is listed as Windows' audio engine saw it.
A graphics card whose memory is full says so while it happens. The
hardware's own error records are read, a virtual machine's vmmem says
whose it is, a page shows what runs in WSL and Docker without a shell
opened in either, and another answers what keeps the PC awake.

- **Game sessions.** The Stutters page records a program's session: its
  pace over the whole of it (average, 1 % and 0.1 % lows), a timeline,
  and every stutter with what the late frame was spent on: the game's own
  work (on its render thread or another, and in which module), the
  graphics driver, reading files, a driver's interrupts, another program
  on its processors, video memory being moved, or waiting. Stutters that
  come at equal intervals say so ("every 5.5 s"). A session is set
  against the same game's earlier ones, with what changed on the machine
  in between (the graphics driver, Windows), and copies as text to paste
  where you ask for help. Press Record a session beside a program's frame
  times, or have every game recorded by itself while it is in front (off
  by default; under Sessions, or in Settings). Read from the kernel's
  events and its samples of the processors: no game is opened or touched.
  Tried on a program made to hitch in four known ways.
- **A session as a picture.** A session's report has *As a picture…*:
  one card with its numbers, its pace over the session with a mark at
  each stutter, what the stutters were spent on, and the machine's parts,
  to save as a PNG or to copy and paste into a chat or a post. It is the
  same sharp picture whatever the window's size. Nothing on it says whose
  machine it is: no computer or user name, no monitor, none of the other
  programs that ran.
- **Energy.** A session's report says what the processor and the graphics
  card drew while the game played, in watt-hours, with the average power
  of each, from their own meters (the processor's energy counter,
  NVIDIA's reading). The rest of the PC is not measured, and the report
  says so.
- **Video memory full.** When a graphics card's own memory is full, a
  program keeps part of what it wanted there in system memory, which the
  card reads across PCIe, many times slower: the game stutters, and
  nothing on screen says why. Now a bar does: which program is short and
  by how much, and which other program holds the most of the card's
  memory, so that closing it makes room. With the window closed it is a
  notification, and the Overview lists it. It is said once it has lasted
  ten seconds; Settings › Warnings switches it off. The GPU page also
  answers, before a game is started, whether one that needs so many
  gigabytes would fit, and which programs to close when it would not.
  Tried with a made-up full card: filling a real one makes whatever is
  running stutter.
- **What keeps the PC awake?** Performance › Sleep answers what `powercfg`
  tells in four commands: who asks Windows to stay awake or to keep the
  screen on (a program, a service by its own name, a driver), each with
  the reason it gives; for a sound device's driver, the programs that have
  sound running on it; whether the PC would go to sleep by itself at all,
  and after how long; the timers set to wake it, the devices allowed to,
  and what woke it the last times. Read from the kernel's own lists and
  the System log; nothing is changed. Who asks, and the wake timers, are
  told to administrators only. Compared with powercfg at the same moment
  on one PC; what woke it is read as Windows describes its record, as no
  PC at hand had slept.
- **Sound dropouts.** The Stutters page lists the sound that dropped
  out, as Windows' audio engine itself saw it: when, for how long, and
  what broke: a program's stream that was empty when the engine came for
  it, recorded sound a program did not take in time, or the sound device's
  own stream, which carries every program's sound. Beside each are the
  programs that were playing then (the engine names the stream, not whose
  it is). A stutter says when sound dropped out with it, and a session's
  report counts the dropouts while the game played and how many came with
  a stutter. A stream that a program leaves running with nothing in it is
  told apart and not counted, and so is the moment a sound begins or ends.
  The engine writes nothing while sound flows, so listening costs nothing.
  No program is opened and no sound is recorded: only that it was missing.
  Tried on silent streams left unfed on purpose: each gap was found, at
  its length.
- **Anabolic stands back for a game.** While a game is in front or a
  session is recorded, Anabolic gives up its high priority: where no
  processor is free, its refreshes no longer run ahead of the game's
  threads.
- **Stutters**: the list goes on saying what a stutter was spent on after
  the recording has ended, and keeps a program's name after it has exited.
- A maximized window is no longer taken for a game where the taskbar
  hides itself.
- **Hardware errors.** Crashes lists what the hardware itself reported
  to Windows: the processor's machine checks, memory errors, PCI Express
  link errors with what is at the other end of the link (the graphics
  card, an NVMe drive), a disk's bad blocks, operations it had to do again
  or failed, drive resets, and file systems found corrupt. Each says
  whether it was corrected and whether the part is this PC's own: an
  error on a mounted disk image, a USB stick or a disk no longer attached
  is told apart from one on the system drive, and a stream of them is one
  line ("375 errors over 2 h"). Checkup has two new items over the last
  30 days: hardware errors, and disk and file system errors on the PC's
  own drives.
- **What is in vmmem.** Windows shows a virtual machine as a process
  called vmmem and does not say whose it is; one of Hyper-V's shows no
  memory there at all. Anabolic names each: the process list's Description
  reads "Virtual machine: " and Hyper-V's name for it (or WSL 2), and its
  details show its state, how long it has run and the memory it holds;
  for WSL the distributions running in it, the most it may take, and what
  Linux itself does with the memory: how much its programs use and how
  much is only files it keeps cached, which it gives back when asked
  (often most of what vmmemWSL holds); and Docker's containers with the
  memory of each. The Memory page lists the machines that are on with
  what each holds: a Hyper-V machine's memory is in use and counted to no
  process. Read from outside (Windows' list of what runs, Hyper-V's
  management classes, WSL's own list and file share, Docker's engine):
  nothing is run in a machine. Hyper-V's names need Anabolic run as
  administrator, or an account in the Hyper-V Administrators group; WSL's
  machine and what is in it are told to any account.
- **WSL and Docker, looked into from outside.** Performance › Virtual
  machines shows what runs in them and what it takes. Of WSL: what its
  machine has in memory and what Windows has set aside for it (the commit
  limit counts the second, and Windows takes out of memory what a machine
  has not touched for long, so the two can be far apart), against what it
  may take; what Linux does with it (programs, cached files, swap), its
  load, and a warning when its programs wait for memory or for the disk.
  Each distribution with what it is, what keeps it running (the programs
  started from Windows in it: a terminal's shell, an editor's server,
  Docker's own; WSL stops a distribution a few seconds after the last of
  them ends), and the file on your drive that is its disk beside what
  Linux uses in it: such a file only grows, and the page says when it is
  gigabytes larger than its content, and how it is compacted. Of Docker:
  every container with its share of the processors, its memory and limit,
  what it sends, receives, reads and writes, its ports and its Compose
  project; those that do not run; the file Docker keeps everything in; and
  what it keeps there as `docker system df` counts it, with how much of it
  nothing uses and Docker's command that removes that (Anabolic runs none
  of them). And the processes in Linux as `ps` would list them, with
  memory, processor share, command line and the container each belongs to.
  All of it is read from outside, through the files a running distribution
  shares with Windows and through Docker's engine: nothing is run in a
  distribution or a container, and one that does not run is not started.
  Reading a distribution's files counts for WSL as using it, so one in
  which nothing of yours runs is read once and then left alone: it stops
  as it would have, a minute later at worst.
- **Whose window is this?** Drag the target beside the views onto any
  window: its process is selected. The window manager is asked; no
  process is opened.
- **Report a problem** (Settings, and the palette) opens the bug form on
  GitHub with this version, the system's and Anabolic's rights filled in.
  Nothing is sent until you post it.
- For assistants and the terminal: `record_session` and `get_sessions`,
  `get_virtual_machines` (with `processes` for those in Linux and `space`
  for what Docker keeps on disk), `get_sleep`, sound dropouts in
  `get_stutters`, hardware errors in `get_crashes`, a full card in
  `get_gpus`, and which machine a vmmem is in `get_process`; the prompt
  "Why does the PC not sleep?"; `anabolic-cli session`, `sessions`,
  `stutters`, `vms` (`--processes`, `--space`) and `awake`, and GPU memory
  in `anabolic-cli program`.
- **The window no longer freezes while Explorer hangs.** With the taskbar
  not answering (Explorer crashed, or is busy), Anabolic's window stood
  still until it did, up to 12 seconds: the notification area icon was
  updated from the thread that draws the window. Now only the icon's own
  thread talks to the taskbar.
- **Explorer's menu no longer goes dead.** Its entries ran the program
  that put them there and did nothing once that was gone (Anabolic moved
  or removed), unless the settings at hand still knew of the menu. A start
  now cares for a menu that is there whatever the settings say, so it runs
  the Anabolic that started last, and the installer takes the entries
  along as it removes Anabolic.
- **"Who is using this?" asks Windows first.** Of a file, Windows itself
  names the programs that have it open or loaded, a library a program runs
  with among them, which a search of handles never found. Only those are
  looked into for the handles, so a program that has nothing to do with
  the file (a game, say) is not opened to learn that. Any other search
  still reads the handles of every program, and now leaves alone what is
  listed under Skip wherever it starts (one started from Explorer's menu
  or with `--find` ignored the list), keeps that list from one run to the
  next, and never opens anti-cheat software.
- XIGNCODE3's helper program (`xxd-0.xem`) is known as anti-cheat
  software: Game mode, limits and searches leave it alone like the others.
- **stalls.log names what the window waited for.** When the window is late
  by more than 150 ms, the call stack of its thread is written beside the
  line, and lines for waits that were not stalls (a hidden window, the PC
  asleep) are gone.
- **Crashes** reads each report and dump once: reading the list again no
  longer reads every file again (2.5 GB of reads a day on one PC).
- Each release now has the symbols of its Windows programs beside it
  (`anabolic-…-windows-x64-symbols.zip`): with them a debugger names the
  frames of a crash dump of that release, and the addresses in stalls.log.

## 0.8.5 (2026-12-16)

The GPU in full: who holds its video memory and what had to be kept out
of it when it was full, its clocks and what holds them back; and three
checkup items for graphics.

- **Video memory per process.** The process list has GPU memory and Shared
  GPU columns, counted as Task Manager's Details tab counts them (GPU
  memory is on by default, beside GPU; `--sort vram` starts sorted by it).
  Overview's apps have a VRAM column. A process' details show each GPU it
  uses: the engines working for it, its memory there, and how much the
  system lets it have.
- **When video memory is full.** A program that wants more of a card's
  memory than fits keeps the rest in system memory, and the card reads it
  across PCIe, many times slower: a common cause of stutter in games.
  Anabolic reads how much each process had to keep out (Windows' video
  memory manager counts it), shows it on the GPU page, turns the process'
  GPU memory cell red, and the Stutters page names it for a stutter that
  happened meanwhile. Tried by filling a 16 GB card past its size.
- **The GPU page** shows who holds its memory, by program, beside what no
  process' statistics count; shared memory over time, with what was kept
  out; the clock over time and the memory clock; power against its limit;
  for NVIDIA's cards the power limit, performance state, what holds the
  clock back (its power limit, its temperature...), the memory
  controller's load and PCIe traffic each way; and how many times its
  driver was reset since Windows started. The processor's own GPU is told
  apart from a card, by the memory the firmware set aside for it.
- **History** keeps each process' and program's GPU memory, and the most a
  GPU had in use and had kept out; a process' history draws its program's
  GPU memory. Days recorded by earlier versions still read.
- **Crashes**: the errors NVIDIA's driver logs on its GPU (nvlddmkm,
  events 13 and 153). They come by the dozen; each burst is one line,
  saying how many and over how long.
- **Checkup**:
  - a program drawing on the processor's own GPU while a graphics card
    sits by, and whether Windows' graphics settings give it the
    power-saving GPU;
  - a monitor plugged into the motherboard instead of the card;
  - display driver resets and GPU errors in the last 7 days.
- **MCP**: get_gpus has the clocks, power, NVIDIA's readings, what was
  kept out of video memory, and the 10 processes holding the most of it;
  get_process each GPU a process uses; list_processes sorts by vram; the
  history tools carry GPU memory.
- The GPU thread now asks each process that uses a GPU for its memory as
  well: about 7 ms of work a second on a PC with 900 processes, from 4.

## 0.8.2 (2026-12-14)

Lighter on the PC it watches: less processor time, and no longer a
gigabyte a day written to disk. The checkup names programs that keep
drawing behind the one in front.

- **Lighter on the PC it watches.** Measured on a PC with 600 processes,
  where it kept a core about 9 % busy on Overview:
  - The GPU column asked every engine of every GPU about every process,
    about 25,000 questions a second, nearly all refused, and listed the
    processes a second time to do it. It asks each process once per GPU
    whether it uses it, and takes the list from the collector: from about
    29 ms of work a second to 4.
  - The window's state was written to disk every 30 seconds, 400 KB each
    time, over a gigabyte a day: egui's memory held every tooltip and
    scroll position ever shown, so it was never the same twice. Those are
    no longer kept; the file is written when something kept changes (a
    column's width, the zoom), a couple of kilobytes.
  - Devices and Checkup read everything again every 30 seconds and every 5
    minutes while their page was the one chosen, even with the window
    minimized or closed into the notification area. That now needs the
    window on screen; otherwise every 10 minutes and every hour.
  - A minimized window draws nothing, as one closed into the notification
    area already did.
- **Checkup: drawing in the background.** Programs that keep drawing
  frames while another one is in front (an animation or a video nobody is
  looking at), named after the program they draw for: msedgewebview2.exe
  for the app that hosts it, a browser's GPU process for the browser.
  Watched for 4 seconds through the graphics runtimes' events, as the
  Stutters page does.

## 0.8.1 (2026-12-08)

Ctrl+K goes anywhere by typing, a blue screen's dump names the driver
to blame, and the DNS cache works again on Windows 11 26H2.

- **Blue screens, explained** (Crashes page), in the manner of
  BlueScreenView and WhoCrashed: the dump Windows keeps of a stop error
  (Minidump, MEMORY.DMP) or of a problem it recovered from
  (LiveKernelReports) is read for the stop's parameters and the driver to
  blame, the one a parameter points into or the first on the stack that
  is not part of Windows: what it is, when it was built, whether the same
  file is still installed, and the drivers on the stack. A dump no log
  names is listed too. In `anabolic-cli crashes`, and `get_crashes` for
  MCP clients.
- **Ctrl+K** goes anywhere by typing: a page or one of its tabs, a disk
  or a GPU, a running program, a service, or an action such as Run new
  task. A tool's name works too: "autoruns" goes to Startup > Everything,
  "latencymon" to Stutters, "pingplotter" to Network > Quality.
- **Fixed:** on Windows 11 26H2 the DNS cache (Network > Hosts and DNS)
  was empty and connections had no names from it: Windows now gives the
  cache's table only to ipconfig and its own WMI provider. Anabolic reads
  it through that provider, as Get-DnsClientCache does.
- **Fixed:** a driver reset Windows had queued to report was listed again
  each time Windows tried to send the report, every few hours, at that
  time; it is listed once, at the time it happened. A stop error's or a
  driver reset's cause is named in words instead of as an exception.
- **Fixed:** Network > Quality said "none are lost" over a server that
  does not answer pings, its row at 100 % lost. It now says that row is
  left out and why.
- **Not on crates.io.** Anabolic is released here only, with its
  installer and zips; the notes of 0.8.0 said otherwise.

## 0.8.0 (2026-11-14)

Most of the small tools a power user downloads one by one, inside
Anabolic: what crashed and what changed before it, every device and its
driver, everything that starts by itself, a process' memory region by
region and its last day, the connection's quality, DNS, data usage and
Wi-Fi, a disk speed test, VirusTotal, and a checkup of what costs speed
without saying so. Anabolic's own memory no longer grows over days.

- **Data usage** (Network page), in the manner of NetworkUsageView: what
  each program received and sent over the last day, week, month or two,
  from Windows' own record (the one Settings' Data usage page reads),
  from before Anabolic was installed too. `anabolic-cli usage`, and
  `get_data_usage` for MCP clients.
- **Upload limits** (Rules page): a rule can hold what a program sends
  to a rate, through Windows' QoS policy, the part of NetLimiter Windows
  can do without a driver of its own; downloads cannot be held that way.
  The limits last until Anabolic quits or Windows restarts.
- **Wi-Fi** (Network page), in the manner of WifiInfoView and inSSIDer:
  the network this PC is on with its channel, signal and link speed,
  how crowded each channel is, the least crowded one to move the router
  to, and every access point heard with its band, signal, security and
  Wi-Fi generation. `anabolic-cli wifi`, and `get_wifi` for MCP clients.
- **Driver packages** (Performance > Devices), in the manner of
  DriverStore Explorer: every third-party driver package Windows keeps,
  with its maker, kind, version, date, size and the devices that use
  it; the old versions no device uses (graphics drivers leave one per
  install) are removed after a question, and Windows refuses to remove
  one a device uses.
- **What changed** (Crashes page), in the manner of Reliability Monitor
  and WinUpdatesView: updates installed and those that failed, drivers
  installed or updated, programs installed and removed, services and
  kernel drivers set up, day by day beside each day's crashes. On Linux,
  the package manager's log. `anabolic-cli changes`, and `get_changes`
  for MCP clients.
- **PC report** (Overview, This PC), in the manner of Speccy: the
  system and firmware, processor, memory and its speed, graphics with
  their drivers, monitors, drives with their health and free space,
  network adapters, what the checkup found, devices with a problem and
  the week's crashes, as Markdown on the clipboard for a forum post or
  a support ticket. No names, serial numbers or addresses.
  `anabolic-cli report`, and `get_pc_report` for MCP clients.
- **Explorer's right-click menu** (Settings, off until turned on), in
  the manner of LockHunter: "Who is using this?" on files and folders
  opens Find handle on the path, and "What fills this folder?" on
  folders and drives opens Disk space there. With Anabolic already
  running, the request goes to it. `anabolic --locks PATH` and
  `anabolic --space PATH` do the same from a shortcut or a script.
- **VirusTotal**, in the manner of Process Explorer: with your own API
  key (Settings, kept encrypted for your account), a module, a file or
  a startup entry is checked in place by its hash: how many engines flag
  it and what most call it; the Startup page's Everything checks every
  entry that is not Windows' own, one every 15 seconds as a public key
  allows. Only hashes are sent. Without a key, the VirusTotal buttons
  open the file's page in the browser, now on startup entries too.
- **Disk speed test** (Performance, each disk), in the manner of
  CrystalDiskMark: large files and small pieces, one request at a time
  and many at once, read and written past the system's cache on a test
  file of 256 MB to 4 GB, which is deleted when the test ends (Windows
  deletes it even if Anabolic does not get to).
- **Hosts and DNS** (Network page): which DNS server answers fastest
  from here, the one in use against Cloudflare, Google, Quad9 and the
  rest, timed in the manner of GRC's DNS Benchmark (from its cache, and
  looked up); what the DNS cache holds, emptied at a click; and the hosts
  file, edited in place and saved after a question, the old one kept
  beside it. `anabolic-cli dns`, `anabolic-cli hosts`, and
  `benchmark_dns`, `get_hosts_file` for MCP clients.
- **USB history** (Performance > Devices), in the manner of USBDeview:
  every USB device this PC has known, the last connected first, with
  when each was first and last connected and last removed, connected
  now or not. `anabolic-cli devices --usb`.
- **Connection quality** (Network page, Quality), in the manner of
  PingPlotter and WinMTR: a ping a second to the router, the DNS server,
  the internet and the server a program talks to most (a game in front
  first), each with its delay, jitter, lost replies and the last two
  minutes as a strip, and in words where the trouble lies: between the
  PC and the router (the Wi-Fi or the cable), past it (the line or the
  provider), or only on the way to the server. A route traced hop by hop
  shows where delay and loss begin. Only ICMP echo requests are sent.
  `anabolic-cli ping [ADDRESS] [--route]`, and `check_connection` for
  MCP clients.
- **For gamers**, what three small tools did:
  - *Timer resolution* (Stutters page): how often Windows' clock
    interrupt fires now, and every program that asked for a finer one
    and what it asked for, as TimerResolution and `powercfg /energy`
    show it. `anabolic-cli timer`, `get_timer_resolution`.
  - *Interrupts* (Performance > Devices): how each device interrupts the
    processor, by message (MSI, MSI-X) or the shared wire, what its
    hardware can do and what it will do after a restart, in the manner
    of the MSI utilities; a device can be switched to MSI or back, and
    its interrupts held to one processor, after a question. Drive
    controllers are only shown: if their driver could not start the new
    way, Windows could not start. `anabolic-cli interrupts`,
    `list_interrupts`.
  - *Standby list cleaner* (Rules page), in the manner of ISLC: the
    standby list cleared by itself when it holds at least a set amount
    and free memory falls under another, only while a game is in front
    if asked, at most once a minute.
- **Checkup** (Performance page): what costs speed without saying so,
  the things otherwise looked up one by one in CPU-Z, GPU-Z, HWiNFO and
  Windows' settings. Memory below the speed its part number is sold at
  (EXPO or XMP off), every module on one channel, mixed kits, no page
  file; a graphics card or NVMe drive on fewer PCIe lanes or an older
  generation than it has; Resizable BAR; Xbox Game Bar's background
  recording, Game Mode, hardware-accelerated GPU scheduling; a monitor
  below its refresh rate or resolution; the power plan and power mode,
  USB selective suspend, fast startup, a restart updates wait for; TRIM;
  a gigabit port held to 100 Mbps by its cable; memory integrity; mouse
  acceleration. Each says what it is now, what it costs and where to
  change it; nothing is changed for you. The Overview names what to
  change. On Linux, the PCIe links, swap, the processor's frequency
  policy, a restart the packages wait for and TRIM. `anabolic-cli
  checkup`, and `get_checkup` for MCP clients.
- **Crashes** (Ctrl+E): what crashed, from Windows' own records. By
  program, with how many times and the module most of its crashes were in,
  or each one: the exception in words ("it used memory that was not its
  own"), the module and where in it, how long the process had run, a .NET
  program's exception with its stack, and the dump Windows kept. Also the
  programs that hung and were closed or stopped responding a while, the
  ones Windows' resource exhaustion detector thought were leaking, display
  drivers it had to reset, and stop errors. Error Reporting's report
  folders reach back past the event logs. The Overview names a program
  that went away three times in a day. From systemd-coredump on Linux.
  `anabolic-cli crashes`, and `get_crashes` for MCP clients.
- **Everything that starts** (Startup page): every place things start
  from by themselves, in the manner of Autoruns: Run keys, Startup
  folders and Active Setup, Explorer's extensions, Winlogon, services
  and drivers set to start, every scheduled task, debugger hijacks and
  the command prompt's AutoRun, AppInit and Known DLLs, BootExecute, LSA
  packages, print monitors and network providers, each with the file it
  runs and who signed it. Windows' own are hidden unless asked; what
  is not signed, not there or off Windows' default comes first. On Linux,
  systemd units and timers, cron, autostart entries, the preload list,
  shell start files and modules loaded at boot. `anabolic-cli autoruns`,
  and `list_autoruns` for MCP clients.
- **Devices** (Performance page): every device as Device Manager knows
  it, the ones with a problem first and the problem in words ("Windows
  stopped it: it reported a problem", Code 43) with what usually helps,
  the driver each runs on (who made it, its version and date, the file it
  was installed from), and the devices known but no longer connected,
  with when each was last there. The Overview names a device with a
  problem. On Linux, the PCI and USB devices and their kernel drivers.
  `anabolic-cli devices`, and `get_devices` for MCP clients.
- **Memory** (a process' details): its memory region by region, in the
  manner of VMMap: its program and DLLs, mapped files, heaps, thread
  stacks and private data, each with what is committed and what is in RAM
  (and of that what only it uses), largest first, with what each region
  is. Read it again later and it shows what grew. Private memory that may
  be executed is marked. It opens the process, after asking.
  `anabolic-cli memmap PID`, and `get_memory_map` for MCP clients.
- **History** (a process' details): its program over the last 24 hours
  or 7 days, whatever its processes and PIDs were: CPU, memory, disk and
  network minute by minute, and each day's processor time, most memory
  and bytes moved. The history now records every program's minutes (the
  ones that did something, and every ten minutes the ones holding memory),
  a few MB a day more. `anabolic-cli program NAME`, and
  `get_program_history` for MCP clients.
- **Give memory back** (Performance, Memory): empty the standby list, only
  its low-priority part, the modified list, every working set or the file
  cache, as RAMMap does, each with what it does and when it helps, and
  afterwards what it freed. On Linux, the page cache.
- **Live kernel dump** (Stutters page, and the System process' menu): the
  running kernel's memory for WinDbg, written without stopping anything,
  as Task Manager writes one: what a driver is doing while the PC stutters
  or hangs. It takes seconds, and several GB on a PC with much RAM: it is
  not started on a drive short of room.
- **Anabolic's own memory stays put.** It kept a little of every process
  it saw start (its command line, its family, its program's icon), and a
  build starts thousands: some 10 KB each, over 100 MB an hour on a
  developer's PC, gigabytes over days. Command lines now go ten minutes
  after their process, family records past 20,000 and icons past 3,000
  programs, paused view or not. A Disk space scan out of sight for 20
  minutes is let go (a drive's tree holds hundreds of megabytes), and the
  page offers to scan it again; the drive's changes are followed only
  while the page is on screen, and picked up where they stopped. Notices
  no longer pile up while the window is hidden.

## 0.7.1 (2026-11-06)

Anabolic starts on a Windows that has never had the Visual C++ runtime.

- **Starts on a fresh Windows.** The exes carry the Visual C++ runtime
  inside them. Before, they needed the Visual C++ Redistributable, which
  most PCs have from some other program but a fresh Windows does not;
  without it Windows said VCRUNTIME140.dll was not found and Anabolic did
  not start.

## 0.7.0 (2026-11-05)

What fills the drives, in the manner of WinDirStat and WizTree and never
slower for it; how the drives themselves are holding up; each boot step by
step, with how the session before it ended; and where a process spends its
processor time.

- **Disk space** (Ctrl+D): what fills a drive or a folder, in the manner
  of WinDirStat and WizTree: the folders as a tree, the file types and the
  largest files, above a treemap of the whole. On Windows an NTFS drive is
  read from its master file table when Anabolic runs as administrator, a
  drive of seven million files in seconds; otherwise folders are read on
  several threads at once. The map is laid out and drawn on a thread of
  its own, so the window never waits for it. What is no longer needed goes
  to the Recycle Bin (the trash on Linux) or is deleted for good, after a
  question, and the sizes follow without scanning again; Windows' own
  files and folders, and the system's on Linux, are refused.
- **Clean up**: what the scan found that can go, said in words with how
  safe deleting it is: temporary files, browser, shader and package caches,
  build output marked as a cache, projects' node_modules, older JetBrains
  versions, crash dumps, the Recycle Bin. What Windows cleans with its own
  tools (update downloads, Windows.old, the hibernation file, WSL and
  Docker disks) comes with the tool to use instead.
- **Duplicates**: files with the same contents, compared by their start,
  middle and end and then whole, read in the background at the lowest
  priority for the processor, the disk and memory. Files kept in the cloud
  and a file's second names are left out.
- **Changes since**: each scan leaves an outline of its larger folders, and
  a later scan of the same folder shows what grew and shrank since.
- **Live**: after a scan from the master file table, NTFS's change journal
  is followed, so the sizes stay true as files are made, written and
  deleted; the Live tab lists what changed since the scan, and the program
  that wrote it when the disk trace sees it.
- The folder picker chooses a folder to scan; the lists save as CSV; the
  line between the lists and the map moves, and stays where it was put.
  The arrows move through the lists as in Explorer: Left and Right close
  and open the folders, Enter too.
- Every text field has a button at its end that empties it, the process
  filter's among them.
- The Overview shows how full each drive is; a click on one opens Disk
  space with what fills it.
- **Profile** (a process' details): where it spends its processor time.
  For a few seconds the system's own profiler samples what each
  processor runs, with the call stack, a thousand times a second; the
  samples are summed by function (its own time and with what it calls),
  as a call tree, by module and by thread. The process is never opened:
  the kernel walks its stacks, and names come from the symbols on this PC
  or the modules' exports. Windows, as administrator. `anabolic-cli
  profile PID`, and `profile_process` for MCP clients.
- **Drive health**: each disk on the Performance page shows how it is
  holding up, as the drive reports it: an NVMe drive's health log, a SATA
  drive's SMART attributes. Wear used, temperature, hours, power cycles,
  unsafe shutdowns, what it wrote, spare blocks, and the sectors and
  errors that mean it is failing, with a verdict in words (Good, Watch it,
  Failing) and the attributes in full. Read in the background every half
  hour; a sleeping drive is not woken. The Overview warns of a failing
  drive, and `get_disks` gives MCP clients the same. On Linux through
  smartmontools.
- **Boots** (Startup page): each of the last boots in its steps (the
  firmware, the loader, Windows to the sign-in screen, the sign-in to the
  desktop; the time the sign-in screen waited for someone apart), with
  Group Policy's time and the slow sign-in steps. How the session before
  ended: who asked for the restart or shutdown and why (Windows Update, an
  installer, you from the Start menu), how long shutting down took and
  how long the PC was off; or that it never shut down, with when it was
  last seen running, a blue screen's stop code and dump. What failed as it
  started (services that did not start or answer, drivers that did not
  load), and how the session went: how long it ran, its sleeps, the
  services that stopped unexpectedly. From the system's own logs (systemd
  on Linux). `anabolic-cli boots`, and `get_boot_history` for MCP
  clients.
- Shift+Delete on the Processes page ends the selected process' tree on
  Windows too: Windows hands the keys on as Cut, and they did nothing.
- `anabolic-cli space [PATH]` shows the same in a terminal: the folders as
  a tree, or the largest files (`--files`) or file types (`--types`). MCP
  clients get it as `get_disk_usage`, which keeps a scan for ten minutes so
  questions about the folders inside it are answered at once.

## 0.6.0 (2026-11-04)

Anabolic in a terminal, its MCP server for an assistant to start without
the window, and services made, changed in full and deleted from the
Services page.

- **Terminal commands:** `anabolic-cli ps`, `kill`, `services`, `service
  restart NAME`, `ports` and more (on Linux `anabolic ps`): what the
  window shows, as tables, or as JSON for scripts (`--json`). Each answers
  through the MCP tool behind it, and refuses what that refuses. On
  Windows they come with anabolic-cli.exe, beside anabolic.exe, and the
  installer puts its folder on PATH.
- **MCP without the window:** a client can start Anabolic itself
  (`anabolic-cli mcp`) and speak to it over standard input and output: no
  port, no key, no window. The MCP page shows the command and the JSON
  for it. It may do what the page allows, except setting limits.
- **Services: new, properties, delete.** Create a service, change
  everything about one (program, account and password, dependencies, what
  it does when it fails), or delete one; Windows' own services can be
  disabled, not deleted. On Linux a new unit goes where systemd keeps the
  administrator's own, and a package's unit is changed through a drop-in.
- Each release file carries a build attestation, which `gh attestation
  verify` checks.

## 0.5.0 (2026-11-03)

Limits Windows keeps on a program's processor and memory, rules that wait
for a program to be busy or in the background and act when something goes
wrong, and Anabolic in the notification area again from the moment you
sign in.

- **CPU and memory limits** (a process' menu, and rules): a process, with
  what it starts, held to a share of the whole machine's processor and to
  an amount of private memory. Windows keeps the cap however busy the
  machine is and whatever the priority. Past the memory limit a program's
  requests for more fail, and most then stop with an error. A rule's limit
  holds all of the program's processes together. Limits last while
  Anabolic runs, and leave Windows' core processes and anti-cheat programs
  alone. On Linux, where systemd holds such limits per service, Anabolic
  says how to set them there.
- **Rules that wait:** a rule's priority, efficiency mode and CPU limit can
  apply only while the program is busy (over a share of the CPU for a
  while) or in the background, and go back when that passes: once it has
  calmed down, or as one of its windows comes to the front. A priority you
  changed meanwhile stands.
- **Rules that act:** each of a rule's watches (private memory, CPU,
  handles, and now a window that stops responding for a while) can write a
  small or full dump, end the process, or write the dump and then end it,
  besides telling you. The dump comes first, so it shows the process as it
  was. A rule writes at most one dump every ten minutes, and Windows' core
  processes and anti-cheat programs are only told about.
- **A Status column** in the process list, beside the name as in Task
  Manager: efficiency mode, suspended, not responding, and limited. It
  joins the columns shown, and the column menu takes it away. A process'
  menu now offers to leave efficiency mode by what Windows says of it,
  rather than by its priority.
- **Game mode without a game:** lowering busy background programs can go
  on all the time, sparing the program in front.
- **Quitting puts things back:** what a rule's condition or game mode
  changed (a priority, efficiency mode) goes back as Anabolic quits, as
  limits are lifted.
- **Starting as you sign in** puts Anabolic in the notification area again,
  without its window. Windows can start it before the taskbar is there:
  the icon used to give up and show the window, and closing that window
  quit. Now the icon waits for the taskbar, and the window shows itself
  only when no taskbar comes within a minute.
- **The icon comes back** when Explorer restarts, for an Anabolic running
  as administrator too.
- **Closed into the notification area,** Anabolic no longer draws its
  window for nobody, and the icon tells of rule and memory alerts, a
  program in many copies and an installed update again: they had gone to
  the hidden window instead.

## 0.4.1 (2026-10-26)

An installed Anabolic that updated itself can be installed again, or
repaired, from the release's installer.

- **Updates through the installer** keep the installer's name from the
  release. Windows remembers the file a program was installed from, and
  installing the same version again (as winget does) looked for a file of
  that name and failed. This holds from the next update on: 0.4.0 installs
  this one the old way.

## 0.4.0 (2026-10-26)

A page that says how the machine is doing, quicker ways to act on what it
shows, and tables whose columns go where you drag them.

- **Overview** (Alt+Home, first on the left): a tile for CPU, memory, disk,
  network and GPU, each with its graph and the app behind most of it; what
  needs attention, with what can be done about it; the busiest apps;
  development ports; what started in the last ten minutes; and this PC in a
  few lines. A click on an app shows its processes alone in the list; a
  right click has what can be done with it.
- **One program in many copies:** when a program runs 50 times over from the
  same starter, usually a script or a build gone wrong, a bar says who
  started them and ends them all at a click; with the window closed, a
  notification does. Browsers and Windows' service hosts run many processes
  by design and are left out. Settings → Warnings changes the number or
  turns it off.
- **Quick filters** above the process list: CPU, memory, disk, network, GPU,
  started in the last ten minutes, services. Several at once narrow the list
  together, and with the text filter.
- **The details have a close button,** as Esc does.
- **Columns in every table:** drag a title to move its column. The order
  and the widths stay, after a restart too; a right click on the titles
  has Reset columns. The process list's column menu now stays open while
  columns are turned on and off, and turning one on or off no longer resets
  the others' widths.
- **Tables scroll sideways** when their columns are wider than the window
  (Shift and the wheel, or the bar at the bottom), instead of squeezing the
  last column to nothing.
- **A row's menu stays with its row:** a list that sorts itself again as
  its numbers change (by CPU, say) no longer moves an open menu onto
  another process.
- **Run new task** (Ctrl+N, or on the Overview): a program, folder, document
  or web address, with administrator rights or without. Without them it
  runs as you do, even from an elevated Anabolic. On Linux it runs as you;
  a program that needs root asks for it itself.
- **Notify me when it exits** (a process' menu): a notification when it
  ends, with how long it ran and its exit code.
- **Development ports** (a tab of the Network page): the dev servers,
  databases and debuggers listening, named by their tool (Vite, PostgreSQL,
  the Node.js debugger and more), and the ports you watch, free or with who
  holds them. Watched ports can carry a name of your own, here or in
  Settings. Free port… ends what holds one, after asking; when a service or
  Windows itself holds it, Anabolic says so instead.
- **CPU on the notification area icon:** a bar up its right edge, amber
  from 90 %. Settings → Window turns it off.

## 0.3.0 (2026-10-23)

Anabolic now has an installer, can start as you sign in, and says what is
new when it updates.

- **An installer for Windows:** `anabolic-…-windows-x64.msi` puts Anabolic
  in Program Files and the Start menu, and Settings → Apps removes it again.
  The zip stays, for those who want a single file; a copy from the zip keeps
  updating from the zip. To move to the installer, run it, then delete the
  zip's folder: settings and history stay where they are.
- **Installed copies update through the installer,** without a window, so
  Settings → Apps always shows the version that runs.
- **Start when I sign in** (Settings → Window): Anabolic starts in the
  notification area as you sign in. On an administrator's account a task in
  Task Scheduler starts it elevated, without asking; that takes the
  installed copy, since a file started elevated has to be where only
  administrators can change it.
- **What's new:** the first time a new version starts, a small window says
  what changed since the version before.
- **Signing out and shutting down:** Anabolic saves its settings and stops
  its kernel traces before Windows ends it, instead of losing what changed
  since the last save.

## 0.2.1 (2026-10-20)

Updates that fail for a moment no longer wait a day.

- **Updates:** started straight from a zip just unpacked, Anabolic is read
  by SmartScreen and the virus scanner for a few seconds, and meanwhile
  Windows does not let the update move it aside. Now the update waits up to
  ten seconds for such a file, and an install that still fails is tried
  again after a minute, five and thirty.
- The bar says when it tries again before why it failed, so a long path in
  the reason no longer hides the rest.

## 0.2.0 (2026-10-20)

Anabolic now runs on Linux too, and on both systems it shows each disk's
partitions, every sensor it can read, and goes back and forward like a
browser.

- **Linux:** the same pages, read from `/proc` and `/sys`, the kernel's perf
  events and netlink, fanotify, and systemd and the desktop over D-Bus. No
  kernel module, no eBPF program. Where Linux works differently, the page
  says how.
- **Partitions:** each disk's partitions in order, with their type, file
  system, label, mount point, space, and the space left unallocated; on
  Linux, with what LUKS and LVM hold.
- **Sensors:** every temperature, fan and power reading, grouped by device,
  with the hardware's own limits. A sleeping device is not woken to be read.
- **Back and forward:** Alt+← and Alt+→, or the mouse's back and forward
  buttons, through the pages and processes visited.
- **Activity:** New recording keeps the last recording, and Back returns to
  it.

## 0.1.1 (2026-10-18)

Anabolic now keeps itself up to date.

- **Updates:** soon after it starts, and then once a day, Anabolic asks
  GitHub whether a newer release is out. A new release is checked against
  the SHA-256 checksum GitHub lists for it, and runs from the next start, or
  at once from the bar that says it is installed.
- Settings → Updates can make it ask first, or not check at all. The check
  carries nothing about your PC.

## 0.1.0 (2026-10-17)

The first release: a Windows task manager that stays responsive when the
machine does not, and answers *who is doing this, and why*, not only *how
much*.

- Processes as a tree, list or apps; who ran on each CPU core and which
  files each disk serves.
- Stutters with frame times, and DPC/ISR time per driver.
- Traffic per program, connections and DNS lookups.
- Process Monitor style activity recording, and a 7-day history.
- Services, startup programs, per-program rules and game mode.
- An optional MCP server for Claude and other AI assistants.
