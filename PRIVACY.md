# Privacy policy

Anabolic runs on your computer and has no account, no telemetry and no
server of its own. This page says what it sends anywhere, what it keeps,
and what its MCP server hands to the programs you connect to it.

Last updated: 2026-12-25.

## What leaves the computer

- **The update check.** Once a day (and when you press *Check now*)
  Anabolic asks GitHub's API for the latest release of
  `RaptorTwentyOne/Anabolic`. The request carries nothing about this PC
  beyond what any download does: its address, and `Anabolic/<version>` as
  the program asking. Installing an update downloads the release zip from
  GitHub. Settings → Updates → *Don't check* turns both off.
- **Names of remote addresses.** The Network page asks the system's DNS
  resolver for the names of the addresses programs talk to, as any reverse
  lookup does.
- **Links you click.** Looking a file up on VirusTotal, an address on
  ipinfo.io or a name on a search engine opens your browser at that site,
  and only when you ask. Anabolic itself sends nothing to them. *Report a
  problem* opens the project's bug form on GitHub with three of its fields
  filled in through the link: Anabolic's version, the system's name and
  build, and whether it runs as an administrator. Nothing is posted until
  you submit the form.

Nothing else: no usage statistics, no crash reports, no identifiers.

What Anabolic reads of WSL and Docker stays on the computer too. It is
read from outside: the files a running distribution shares with Windows
(the processes in Linux with their command lines, its memory and load),
your `.wslconfig`, where each distribution's disk is kept, and what
Docker's engine tells of its containers over its local pipe. Nothing is
run in a distribution or a container, and none of this is stored.

## What stays on the computer

- `%APPDATA%\Anabolic` (Windows), `~/.local/share/anabolic` (Linux):
  settings.
- `%LOCALAPPDATA%\Anabolic` (Windows), `~/.local/share/anabolic` (Linux):
  - the history: every 10 seconds while Anabolic runs, the machine's
    totals and the processes that led, started or exited, with their
    names. It is kept for the days chosen in Settings (7 by default) and
    can be turned off there;
  - Activity recordings, memory dumps and exports, only when you make
    them. Recordings list the files, registry keys and connections a
    program used; a full memory dump holds everything the process had in
    memory, passwords and keys included;
  - the outlines of disk space scans (in `space`): the names and sizes of
    the folders of a megabyte or more of each scanned drive or folder, the
    last 40 of each, to compare a later scan with. Turned off on the Disk
    space page's *Changes since* tab;
  - game sessions (in `sessions`), when you record one or have games
    recorded by themselves (off by default): a game's pace and stutters,
    how often sound dropped out while it played (a count: no sound is
    ever recorded), the names of the programs and drivers that ran beside
    it, what the processor and the graphics card drew, and this
    PC's Windows build, processor, graphics card and its driver. The last
    100 are kept; each can be deleted on the Stutters page. A session's
    picture is made when you ask for it and goes where you save or paste
    it: it carries the game's name, the session's numbers and those parts
    of the PC, and neither the computer's name nor yours;
  - `stalls.log`: the moments Anabolic's own window fell behind, with the
    functions it was in.

Delete these folders to remove all of it.

## The MCP server

The MCP server is off until you turn it on. It listens on `127.0.0.1`
only, so other computers cannot reach it, and every request must carry the
key shown on the MCP page.

What a connected program can do is what you allow there: reading the
machine's state, recording activity, acting on processes and services,
writing memory dumps. Each kind can be turned off. Whatever a tool returns
(process names and command lines, those of processes in WSL among them,
file paths, connections, the names of virtual machines, distributions and
containers, recordings) goes to the program that
called it, and from there to whatever service that program uses, such as
an AI model's provider. Their privacy policies apply to it from then on.

## Contact

Questions and reports: open an issue at
<https://github.com/RaptorTwentyOne/Anabolic/issues>.
