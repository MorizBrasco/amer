# The game's side of the system on a PC

The renderer (`docs/PC_RENDER.md`) replaced what the game asks of the graphics card. This is about everything else it asked of the console:
how it is started, memory, files, saves, the player, work in the background, sound, input. It is a PC program: Windows starts the
game's own exe, what Windows has is asked of Windows, and what only a console has is code of ours (`crates/hustler-pc/src/system/`,
`crates/hustler-input`, `crates/hustler-sound`). Nothing of the layer that ran the game before is compiled any more.

Nothing here translates calls. A console function that has a meaning on a PC is replaced by a PC function that does it; one that has none
goes away where the game calls it.

## The program

`hustler pc-program <the game's exe> <out> [<the version's name>]` (`system/program.rs`) writes a copy of the exe with two sections added at its end.
No byte of the game's code moves.

- `.pcdata`: what our library needs of the original (its hash, its headers' values), what this version is called, a new import table, exports. The name
  is there so that no two versions have the same file: what is new in one is in our library, and launchers tell programs apart by their files.
- `.pctext`: one jump, to our beginning.

The new import table begins with our library (`hustler_game.dll`, function `hustler_start`) and goes on with every function of the original's
that this Windows has: 437 of 587, asked of Windows when the program is made. Their addresses go straight into the game's own slots, before
any code of the game's runs. That matters: Windows calls the program's thread callbacks for every new thread, ours included, and they call
plain functions of the C library.

Three things that are easy to get wrong:

- Windows passes over a library whose first address slot is empty. Our own row's slot therefore holds the name's address in the file.
- The name of a library has to lie in a section of the file like any other text; ours are written into `.pcdata`.
- Libraries whose names Windows knows but that mean something else on the console (`ws2_32`, `winhttp`, `gameinput`) are never asked of Windows:
  the game stays off the network.

Windows starts it; our library sets everything up on the program's first thread and jumps to the game's own beginning. The process *is* the
game's program, so its thread-local storage, its exception tables and its handle are the real ones: 53,246 rewritten reads of the thread's
storage, which mapping the exe like a library needed, are gone.

The program needs beside it: `hustler_game.dll` (`apps/game`) and `render.pack` with its list `render.pipelines` (PC_RENDER.md). The game's folder is
the program's own or `LARP_GAME_DIR`. `packtool` (`apps/packtool`) says what is in those two files, takes them apart and puts them together again; the
binding data for programs that are new come from the old layer's writer (`geometry/pack.py`), which it starts for `packtool build`.

## The start

`src/start.rs`, from Windows' first call to the engine's own beginning, about two seconds, all of it on the program's first thread:

1. A game that begins anew waits for the one before it to be gone.
2. The program says which original it was made from. Another build ends here.
3. Folders: the game's, the player's (`<data>/7952987A/`: `saves`, `storage`, `temp`, `settings.ini`, `crashes.log`), and what can be made again
   (`<cache>/`: `pipelines`, `dstorage`, `images`). What can be made again leaves the last 4 GiB of its disk alone: they are the saves'.
   (The process that only compiles pipelines goes no further than this: PC_RENDER.md, "Pipelines before play".)
4. Nobody else plays with the same saves (`system/alone.rs`): two would write over each other's. A file in the player's folder is held open that nobody can
   open meanwhile. If another game has it, that one's window comes to the front and this one ends; if it is just about to end, it is waited for.
5. Mods (`src/mods.rs`): others change the program as it is, before us. If there are any, the header in memory gets the original's size back first
   (`program::original_size`): script extenders such as VISE look through the memory for a program of exactly that size.
6. The settings, for the next steps ask for them.
7. The engine's recording threads: that step aims the engine's instructions at larger arrays, so it comes before everything that copies instructions.
8. The card and its device; the size the game draws in; the sound; the changes in the engine; those for a picture that is not 16:9; the settings' hook;
   the renderer.
9. The system: its services, memory, files, and the last free places of what the program asks others for. One that nobody fills ends the start by name.
10. Input; it leaves the game alone while our menu is open, and never else: whoever watches a test can take over at any time.

Whatever goes wrong is said in the log, and in a window if there is nobody to read one. What tests ask for (`LARP_SCENE`, `LARP_PC_CENSUS`) comes in
between and does nothing otherwise.

## Settings

`src/settings/`. One file, `settings.ini` beside the saves, with the keys and meanings it has always had, so other programs that share the saves
read it too: a key we do not know is said in the log and left as it is, and a change replaces one line. The keys of the earlier layer that are no option here are
known (`settings/before.rs`): one line names those that are set, and two that have another name here are said. An editor may write it in any of the usual ways.
Whoever has it open just then is waited for, up to three seconds; if it cannot be read at the start, the panel says so.

Most options are fields of the engine's own settings, for which the console's version has no menu. They go into every block of settings the engine is
about to make current, the first one included. Some are ours: `frame_rate` also sets how long a frame takes (`render/frames.rs`), `display_mode` the
window, `output_size` how large its buffers are (PC_RENDER.md, "Present"), `texture_detail`, `first_person` (F7), the people and cars in the streets, and the four effects of the screen that the engine has no setting
for. `upscaler`, `upscaler_mode` and `ray_reconstruction` say who makes the picture as large as the screen ("Upscalers"). `frame_generation` and `reflex` are
there with NVIDIA's files (`render/streamline.rs`). The rest belong to things this program does not have yet, such as the high range. The log names those
that are set.

`frame_rate = auto` goes by the screen the window is on, and follows it to another one or to another rate (`system/window.rs`). The engine's field
gets the lowest of the menu's rates that is no lower than the screen's, 60 at the least: its clock moves on by one such frame at the least, so frames
that come faster would make its time run too fast. What is shown is held just below the screen's rate, `r - r * r / 3600` (116 of 120, 138 of 144,
224 of 240), so a screen of variable refresh stays in its range. On a screen of fixed refresh one picture is shown twice now and then; there a number
does better. The rule is the earlier layer's (`framecap.rs`, `frame.rs`). Without the option nothing changes: the engine's own rate counts.

**Pictures that are not 16:9** (`src/wide.rs`). The engine lists five sizes, all 16:9. Every other one of the option's (5120x2160, 5120x1440, 3840x1600,
3440x1440, 2560x1080 and the 16:10 ones) needs changes at some hundred places of its code, all made before it runs: the size, the camera's shape, how
the interface is laid out, the map, the loading pictures. They are VI-Ultrawide's (by outcome), kept in `crates/larp-ultrawide`. All of them are compared
first; if one does not fit, none is made, the log says which, and the next smaller size of the engine's is shown. The size comes from `LARP_RESOLUTION`, or
with `LARP_ULTRAWIDE=1` and no size from the screen, whatever it is, up to 6144 wide. In a picture wider than 16:9 the cutscenes have no black bars
(`LARP_NO_LETTERBOX=0`: they have). Drawn at more than 4096 pixels of width itself (`LARP_PC_SCALE=1` at 5120) the game's lights have no room to count
their tiles: a fault to expect there.

**While the game runs** the player changes them in the menu (F10, `src/panels/`). Ours change by themselves. For the engine's own, the function its
keeper of settings is asked by once a frame, whether there is anything to do (+0x4F6C90), gets a step before it: a copy of what is current with the
new values in it goes to the keeper's own function for that, the way the console's menus would do it, and it makes them current when it is time. It is
given one change at a time: while a former one still waits, the next one does too. What counts from the next start only goes into the file: whenever the
engine makes settings current, such an option has what it began with.

**The four effects** (`engine/effects.rs`) are left out at their source, so that no work is done for them and no program of the game's is another one:

| | |
|---|---|
| dark edges | after the engine has worked out the colours and strengths of the darkening towards the top and the bottom of the picture (+0x25F2A60), they are white and nought |
| vignette | the same for the darkening of the corners (+0x67E110), except the one while aiming, which has an option of its own |
| heat haze | the engine asks itself whether a frame has any (+0xAA1290): it has none, and the engine skips that part |
| depth of field | the object that has it knows a way to be off; it is that at the beginning of every frame |

### PC Config

`src/pc_config/`, `crates/bbc-mods` (fxceless's, GPL-3.0-or-later). An entry of its own below Settings in the pause menu opens the game's own Settings screen
with the options of this program: the same values in the same files as in F10, which keeps everything. What stands where is one table (`rows.rs`). A row nothing
goes by yet is grey and names the job it waits for; it wakes by itself once the settings know its key and something here goes by it.

A change waits for *Apply*, so several have the engine make its pictures anew once. *Restore All* is held, asks first, and then waits for *Apply* too. On this
screen X and Y change places, buttons and pictures alike, so that the held one is X as elsewhere in the title. What the title's code should look like is compared
before anything is changed; where it is not so, the menu stays as it was and the log says why.

| Switch | |
|---|---|
| `LARP_NATIVE_PC_CONFIG=1` | the entry and its screen. Off by default; on trial until the end of January 2027: by then it is the default or gone |
| `LARP_MENU_SEE_THROUGH=1` | with it: the right stick pressed, or its key (C), shows the game behind the rows, without the menu's backdrop and blur; pressed again, or on leaving, all is back (`hustler-input/src/seethrough.rs`). Off by default; on trial until the end of January 2027: by then it is the default or gone |

## What is changed in the engine

`src/engine/`, apart from the functions that reached for the console. Each change compares the bytes it replaces.

| | |
|---|---|
| `threads` | eight recording threads instead of five |
| `jobs` | workers look a moment longer for the next job before they sleep (below) |
| `batches` | room for four times as many batches of jobs at once: when there is none left the engine stops itself, and on a busy PC batches last longer. `LARP_JOBPOOL_SCALE=<0 to 64>` says how many times (0 or 1: as the engine has it) |
| `order` | the longest recording job goes first (below) |
| `halves` | two threads record the lighting (below) |
| `beside` | dispatches run beside the drawing, though there are eight recording threads (below) |
| `ranges`, `tables` | two races between recording threads that a PC's speed brings out |
| `loading_frame` | a third race, between the loading screens' frame and the steps of the start: a few seconds after the start the engine stopped itself, rarely (2 of 243 starts on `prior-base`, #94). When a frame was about to, the log says so. `LARP_LOADING_GUARD=0` leaves it out |
| `textures` | streaming of textures names files and levels instead of memory |
| `small` | the upscaler there is only on the console; a limit on how far the camera turns in a frame; how far reflected light reaches at the finest quality; the limit on how far apart the light's probes are, which the engine overwrote (after "ultra" every other quality was dark, dotted and slow); the dark edges when aiming |
| `sun_shadow` | how sharp the edges of the sun's shadows are (`sun_shadow_sharpness`, `LARP_SUN_SHADOW_SHARPNESS=<100 to 2000>`, in hundredths of the engine's own; 800 if nobody chooses, as on `prior-base`): the two places that turn the sun's size into half an angle read a number of ours |
| `upscaler` | who makes the picture as large as the screen, and how large it is drawn ("Upscalers") |
| `small` | a limit on how far the camera turns in a frame; how far reflected light reaches at the finest quality; the limit on how far apart the light's probes are, which the engine overwrote (after "ultra" every other quality was dark, dotted and slow); the dark edges when aiming |
| `budget` | room for the back buffers of this output |
| `rain_range` | the ground's fog jumped in the rain |
| `first_person`, `view_angle`, `crowds`, `effects` | what the player's settings ask for |
| `weather`, `rain` | only when asked for |

### Workers that look on

The engine cuts the work of a frame into some 5,000 jobs of about 20 microseconds, for thirteen workers in two pools. A worker that finds none sleeps at
once, and whoever has a new one wakes it. On a PC both together cost as much as such a job, and half of that is paid by the thread that has the job, often
the one the frame waits for. So a worker looks on for 30 microseconds before it sleeps, and counts as awake meanwhile, so that nobody wakes another one for
what it will find. In a drive through the city 1,069 jobs a frame were found so, and the times asleep went from about 1,350 to 283.
`LARP_PC_JOB_LOOK=<microseconds>[x<workers>]` says how long and how many at once, `0` leaves it as the engine has it; several with commas between them take
turns of ten seconds, and the log tells them apart.

### The longest recording job first

The render thread cuts a frame's draws and dispatches into some fifty jobs and queues them in a ring, in the frame's order; the recording threads take the
oldest. Measured in a drive through the city (583 frames, eight recording threads, 54 ms of recording a frame):

| | |
|---|---|
| the lighting's job takes | 9.6 ms |
| it was begun, after the first one | 3.9 ms |
| all were done | 13.9 ms |
| the lighting was the last one done in | 572 of the 583 |
| the same jobs with the longest first (worked out) | 10.0 ms |
| the least there can be | 9.6 ms |

A thread that comes for a job gets the longest one that can begin now, if it takes at least 3 ms and at least half as long as the rest would keep the other
threads busy. How long each kind takes and when it can begin is measured whenever one is recorded. Half of the threads always keep the ring's order: the engine
hands command memory out in it, and if every thread were in a job ahead of its turn, the first one in the ring could wait for them and they for it. Whoever
records a job of 3 ms or more has a higher priority meanwhile, for the engine's workers stand above its recording threads.

`LARP_PC_JOB_ORDER=0` leaves the engine's order. The log has a line either way ("recording: ..."): when all jobs were done, how long it was until the next
frame's, which one was the last, and the longest ones.

### The lighting in two halves

With the longest job first it is the lighting's job alone that says when a frame is recorded: in a drive through the city it was the last one done in 97 of
100 frames, 10.7 of 11.0 ms, and the next longest takes 6.3. So two threads record it (`engine/halves.rs`).

The engine queues the job once; in place of that call ours queues it twice, and each record says which half it is. Both threads go through the engine's own
function. The first leaves it about half way, at the cut. The second goes all the way, but leaves out the 82 steps in front of the cut that give the card
work: they are in the first one's list. What the function says in front of the cut on top of them (states of textures, targets, what the shared tables
show) both do, for it counts for the list it is said in. The card runs the lists in the frame's order, whoever recorded them, so what one step has it write
the next still has it read.

In the processor's memory a step in front of the cut counts lights that one behind it asks for, and three numbers go from behind the cut to the next frame's
front. The second half waits at the step that asks until the first is past the one that counts, and all of them are right. It gets there some
milliseconds later, so that is rare; the log says how often it waited, and how long.

The two are kinds of their own for the order above ("lighting" and "lighting, second half"), and no thread takes the second as long as the first is in the
ring.

**The job is whole unless asked for** (24 Dec): in halves the shadows are far too dark, and why is not known (27 to 30 of 100 pixels of a view of the city at noon
under a tenth of white, 9 to 11 with the job whole). `LARP_PC_JOB_HALVES=1` has it in halves, `turns` whole and in halves by turns of ten seconds (the switch is there to
find the fault, until 31 January 2027). After a start with one of the two, a scene's `halves on|off` does the same in a world
that stands still, where the pictures of both can be compared.

### Dispatches beside the drawing

The engine records some of a frame's dispatches into lists for queues of their own, and the card does them while it draws. Each recording thread has a
second context for such lists. The engine numbers its contexts by the bits of one word, twelve in all: with the render thread's and one for each of
eight threads three are left. `engine/beside.rs` lends them:

* A thread gets one together with a job that needs it, and gives it back when it comes for its next job. What the engine keeps of a pair of contexts is
  written into both when it is lent. A job needs one if the function that records it does; 59 functions are known that do not, and every other is taken for
  one that does.
* As long as nobody has one to spare, a thread takes a job that needs none; if only such jobs are left, it is done for the frame. One context stays with the
  jobs in their order, so that three long ones cannot wait for an earlier one that gets none.
* The engine sends these lists in the order of the frame's jobs, and has a place for each of 64 jobs until its turn comes. A job has to wait for the one 64
  before it, which with the longest job first would be the rule. Here there are 256 places, more than a frame has jobs.
* The turn waits for every job. Where a thread has no second context to say that its job left none of these lists, it says so itself, when the job is
  recorded. (Not earlier: jobs that only draw signal the dispatches and wait for them, and what they do so with is kept in the job's place.)

**Which work.** The engine tells sixteen kinds of dispatches apart (a bit each) and asks wherever it has some of one whether that kind goes beside the
drawing. With one context for each thread all twelve it uses may. With three to lend that is too much: 17 of 78 jobs need one then, among them the lighting,
which has it for 12 of the 16 ms a frame is recorded in; four or five of the eight threads find nothing to do meanwhile. So `beside.rs` knows for every job
which kinds it needs one for (59 functions need none, 12 are known with their kinds, any other always gets one), and these kinds go unless told otherwise:

| Kinds | What | On the card, ms |
|---|---|---|
| 0x40 | the job at `+93CD10` | 0.64 |
| 0x1800 | the job at `+C02530` | 0.32 |
| 0x4000 | the wind on the water, `+1258AD0` | 0.25 |
| 0x2 | general work, `+47DF60` | 0.24 |
| 0x1 | `+C4CE50` | 0.08 |
| 0x400 | the ocean's waves (0.02 in the city, 0.64 at the beach) | |

Of those left out the lighting's (0x4, 0x8, 0x8000) and 0x200 would bring more on the card and cost more in recording than that. The pass that shoots the
lighting's rays had its second context wait for the ray structures (0x40) even when its own rays went with the drawing; its question is ours now. Measured
with the choices taking turns in one run, a frame is shorter by 0.2 to 1.6 ms in the city at noon (of 17 to 20), by 0.8 to 0.9 in the rain at night (of 16
to 20) and by 0.5 to 0.6 at the beach (of 14 to 17).

Work without a kind of its own asks by 0x2, and is recorded by functions in tables. If one of those comes in a job without a second context, its work stays
with the drawing; the log's line says how often. (At their own calls only. Jobs that draw ask the same for the marks they leave for such work, and one of them
told "no" was a mark nobody left: the game stood still.)

`LARP_PC_BESIDE=0` turns it off by the engine's own switch; then all dispatches stand in the lists that draw. `on` takes all kinds, a hexadecimal number
those; several with a `+` between them take turns, a stretch between two reports each (`LARP_PC_RENDER_EVERY=<frames>`). The log's line about recording says
how long threads waited for a context, and the one about lists how many each queue ran.

## The census

`LARP_PC_CENSUS=<file>` (`system/census.rs`) counts every call through every import slot and every request for a service, with who asked, a line
each ten seconds. Of a tour through the city (seven minutes):

| | |
|---|---|
| Places called at all | 659 |
| Services called | 65 of 161, and 40 of those only by the online service's library |
| Decoder and reverb commands | 8,600 and 467 a second |
| Pages mapped | 53,276, all at the start |
| Files opened / read | 81 / 107,368 at the start, 4 reads a second later |
| Clock asked | 593,000 times a second |

## The services

The game reaches the console's services through 161 small functions of its own. Each asked a helper for an object by two identifiers and
called one of its methods. Eighty-odd are replaced at their first instruction by ours (`system/services.rs` has the table: where, how each
begins, what stands in its place). So no object of the console's exists any more, and no library is looked for.

The helper itself is replaced by one that finds nothing. A function that is not in the table then answers "not implemented" (or no, or nothing),
which the game handles everywhere, and the log says once who asked:

    the game asks for a service there is none of: +55dce7c, asked at +5a75f9e

**The online service's library is part of the exe** (+0x55EA000 to +0x5640000, with its own HTTP client). It is begun by one call (+0x55EA1B0), whose
answer the game does not look at. That call does nothing here. Everything else in the library checks whether it was begun and says that it was not;
the game takes that as "no service". With it go the calls that made up more than half of the services' traffic.

### Tasks

`system/tasks.rs`. The game has queues of callbacks with two ports, one for work and one for telling that it is done. A port's callbacks run when
asked for, on the Windows pool, on the pool one after another, or at once.

For work it does not wait for the game hands in a block of 0x38 bytes: queue, context, callback, and room for us, where the answer and the size
of the outcome stand. **The game frees the block in the callback, or as soon as it reads an answer other than "pending".** Hence:

- what is needed of the block later is copied when the work begins;
- the answer is written last, and whoever waits is woken by the address alone (`WaitOnAddress`);
- work that is called off before it began never looks at the block again.

A callback handed in is always run, also by a queue that has ended: a block is only freed by its own.

### The player

`system/user.rs`. One, signed in from the start, grown up, allowed everything a player may do; no token, because there is no service that
would want one. **Their number must stay 0009000000000001: the saves are filed under it.**

### Saves

`system/saves.rs`. The files are those the saves always had, so either way of starting reads the other's:

    <data>/7952987A/saves/0009000000000001/<configuration>/<slot>~<hash of its name>/v<n>/
        manifest   the slot's name, the name to show, the parts' names, each behind its length
        blobs      how many parts
        0, 1, …    the parts, by name

- A change is written into `v<n+1>.new`, flushed, and renamed: a version is there whole or not at all. What the change leaves alone is linked.
- Reading takes the newest version that is whole and removes nothing. If there are versions and none is whole, that is an error, not an empty slot. The
  next save into it puts them out of the way (`v<n>.broken`; nobody deletes them, and no version of the game looks at them) and begins anew.
- Once the new version is in its place and has been looked at, the ones before it go, but for two: the last one, and the one there was when the game
  started. If a whole evening's saves turn out to be of no use, those of the evening before are still there.
- **What somebody else has open** just then is waited for, up to five seconds for one thing the game asks (`system/patience.rs`): a virus scanner or a
  backup looks into every file that is a moment old, and Windows renames no folder as long as anybody has a file of it open.
- **A slot Windows keeps from being read**, all of it or a part, is an error at first and not an empty slot, or the next automatic save would go over it.
  But the game asks for the list of slots before all it does with saves, and reads a part of each; so only the first time: from then on the slot is left
  out until all of it can be read, the others can be played, and nothing is written to one whose names cannot be read.
- A file that leads elsewhere is no save's. One that OneDrive looks after is marked as well, but it is itself.
- Everybody who touches the saves waits for those who asked before, updates under way included.
- 256 MiB in all, 16 MiB in one update.
- When the game ends, updates handed in have eight seconds to get to disk. (It takes some hundredths of a second.)

### Moving in

`src/move_in.rs`; `MOVE.cmd [<folder of the version before>]` starts it as `hustler move-in`. A player of Scarlett's `prior-base` brings along what is
theirs, in one step. Nothing in the old folder is written to, so going back to that version is starting it.

| what | how |
|---|---|
| `saves`, `storage` | copied as they are, the game's own settings (picture, controls, sound) among them. If the old game writes meanwhile, nothing is moved |
| `settings.ini` | the same file; a value that is none here becomes the nearest there is, with the old one behind it as a comment. `borderless` becomes `display_mode`. What nothing here does yet stays (`src/settings/earlier.rs`) |
| `options.ini` | two of its options stand in `settings.ini` here (`depth_of_field`, `aim_vignette`), one in `bindings.ini` (`prompts`). The rest waits for the launcher (RB.LAUNCHER) |
| `bindings.ini` | a new file. Every key presses the pad's button it pressed (`AutoPadLayout = 0`), the mouse is as fast as it was, and actions with a line of their own here keep their keys. `vehicle_camera` becomes `VehicleAutoCenter`. The other lines stand at its end as comments (`crates/hustler-input/src/mnk/earlier.rs`) |
| the game's program, `render.pack`, `<cache>` | made anew: nothing of the old version's cache is of use here |
| mods | not moved; `START.cmd` starts without any |

Everything is made in `moving-in` first. Then what was here goes into `before-move-<n>` beside the saves, part by part, and the new takes its place; if one
part fails, those before it go back. Where there are saves already, the player is asked first. A folder that has the saves and no `bin\launch.ps1` is another
program's: only its saves come.

**`MOVE.cmd back`** (`hustler move-back`) puts what was here before the last move in its place again, also after one that was cut off. What was here until
then, with all that was played since, goes into `after-move-<n>`. Neither ever deletes a save. Saves made here can be played on `prior-base` as well: its
launcher takes them in (Setup, Import saves).

**In which order**, by hand and for the launcher (RB.LAUNCHER):

1. End both versions. `move-in` refuses while this one plays; the old one it only notices when that writes a save meanwhile.
2. `MAKE.cmd` with the game's folder: makes `bin\larp.exe`.
3. `render.pack` and `render.pipelines` beside it, as `README-HUSTLER.md` says.
4. `hustler move-in <old folder> <this folder> <its data folder>`. It ends with 0 when all is moved, with 1 when nothing is (the reason is on stderr), and with
   3 when there are saves here already: ask the player, then the same again with `replace` behind it. What it prints is meant for the player.
5. `START.cmd`. The first start compiles everything: 8.5 minutes with 14 threads on a Ryzen 7800X3D, with 2.2 GB on disk ("the step before play" in
   `docs/PC_RENDER.md`); fewer threads take longer. "Play now" does not wait for it. Resolution, frame rate and display mode are the player's
   own from `settings.ini`; `START.cmd` has some for whoever set none.
6. To go back: `hustler move-back <this folder> <its data folder>`, or just start the old version.

### The game and its machine

`system/title.rs`. The game's number; the names of the machine (the game picks its settings by them); the screen's high range; the folder for other
files, a real path; no network; the game as a package that is there whole; the add-ons the player says they own (`LARP_OWNED`), and no
others.

## Memory

`system/memory.rs`, `system/pieces.rs`, `system/streamed.rs`, `system/imports.rs`. The console gives a program pages of four kinds and lets it say which of them show the
same memory. Here all of it is ordinary memory from Windows, and the renderer lays the card's view over it where a draw needs one
(PC_RENDER.md, "Space").

| What | On the console | Here |
|---|---|---|
| The engine's own heaps | one range each | the same, each one piece for the card |
| The heap both processors use | one range, mapped piece by piece | a range of our own, given a piece of 16 MiB wherever the engine's allocator hands something out for the first time |
| The engine's pools of objects | the smaller console: 220 MiB of pages shared by all, put behind whatever part is in use | each has memory of its own, with either console's settings (as on the larger one), and the heaps they are in are as large as there |
| Render targets | aliased pages | the engine's pool with a table of our own; the pictures themselves are the renderer's |
| The frames' data | written combined | the first 120 MiB on the card, the rest ordinary memory with a copy (PC_RENDER.md) |
| Streamed resources | a pool of 64 KiB pages, mapped twice | `streamed.rs` |
| `XMemAlloc` and its like | the console's library | the engine's own heap; what it wants below that, whole pages of 64 KiB, are pieces |

**Memory the card is shown where it lies.** The card writes results the processor reads, and reads what the processor writes with no window around it, in
the middle of the engine's heaps. The renderer opens that memory for it (`Space::show`). Windows can open memory by its address: then it reads the first
byte of every page and writes it back. That is not one step, and what another thread wrote to that byte in between is lost: with twelve threads counting
in the first words of 4096 pages, about 140 of the counts for each time. The engine's heap for small blocks has its books there, one word at every 16 KiB with
the first free block and how many there are. When it lost a step of them, two threads got the same block, and the game crashed some milliseconds later, wherever that
hurt first; that was one start in ten, or in three on a bad day. The other way is by the handle of a section, whose bytes nobody touches; but Windows
(11, build 26300) keeps such a section for good, whatever is closed, even when the process is gone. Every start of the game cost the PC 2 GB until its own next
start: after some 40 of them nothing was left to promise to anybody. (`nothing_stays_behind_when_the_program_ends` sees to that: it starts itself and looks.)

So a piece is opened by its address *when it is new* (`system/pieces.rs`): nobody has it yet, there is nothing in it to lose. It is let go again at once
(`Evict`), and comes into the card's reach as a whole when somebody first wants to see it there (`MakeResident`, which touches nothing). Bytes of two
pieces cannot be opened as one. So no block of the shared heap may cross from one into the next: the engine's allocator can see to that, it does it for
pages of the card's elsewhere.
Memory that came from somewhere else is still opened by its address, no more of it than somebody asks for; the log counts those, and there are none.

**Streamed resources.** The engine asks for a resource's chunks all at once and gives them back when it likes, in pieces if it likes: a chunk
of 64 KiB may come back as 13 parts of 4 KiB and later 3 more. So the pool counts parts, not chunks. What is under 61,442 bytes shares a page with others
of its side (processor or card), everything else gets pages of its own in blocks of a power of two. 256 MiB of what came back stays filled with
what was in it, for it is often asked for again.

- The renderer hears of memory that goes back **before** anybody else can get it (`render::memory_goes`).
- A place a read is still going to rests until the read has landed (`reads::into`).
- When nothing is left the engine asks again next frame. After 16 refusals in a row we wait up to a millisecond for something to come back.

How much the engine aims for (its *budget*) is the console's. A card with less than 10 GiB, or a figure of the player's, lowers it by the same ratio
for every category.

## Files

`system/files.rs`, `reads.rs`, `streams.rs`, `store.rs`. The console had a chip that read, unpacked and put in place, and a service to give it orders.
The engine has one object for that (its "device" for the game's files) and calls it through its functions only. Those functions are ours, so the service is
never asked for.

- **Paths** all go through one function of the engine's. The game knows two drives: `g:` is its folder, `t:` the folder for what it needs for a while.
  A machine may have drives G: and T: of its own: a path that already begins with one of these two folders, or with the one for what the game keeps
  besides its saves (which it is told by its real path), stays as it is.
- **Files** stay open once opened. They are opened for overlapped reads, so any number of threads read one at once, each at its own place.
- **A packed file** (`RDS5`) is a table and blocks. A word of the table says where a block lies, how it is packed, and which bytes of the
  whole it has: not at all, as zlib, or as a texture packed the console's own way, by format. A packed block can only be had whole, and
  the engine never asks for less.
- **Streams**: the engine puts reads into one, hands them in, and asks now and then whether they are done. Handing in is one list appended to another.
- **Threads**: a quarter of the processor's, 2 to 6. A read has one of three degrees of urgency; the more urgent pays less of what it costs
  (1 : 4 : 16), and whoever has paid least is next. So music does not wait for scenery, and scenery is never forgotten.
- **What fails** because the file cannot be read just then (a drive wakes up, a cable was touched, Windows has no memory for the read) is tried again
  for two seconds, and for ten if the drive has gone. A handle to a drive that went stays dead though the drive is back, so the file is opened anew
  meanwhile, if it is still the same one. Bytes that make no sense are read once more. Then it is said with file and place, and its bytes are
  nought. Whoever waits goes on.
- **A read into a texture** goes to the renderer's memory for it (`render::landing`), which hears when it is there (`render::landed`).

### Textures kept unpacked

Unpacking a texture takes longer than reading it. `<cache>/dstorage/data.bin` and `index.bin` keep them as they are once unpacked, by file (name, size,
time), place and format; both files begin with a sum over the unpacking code, and another sum empties them. The layout is that of the versions
before, so their folders are still good. Data goes first and the entry behind it, each with a sum: a run that ends in the middle costs at most what it
was writing. At most 20 GB (`LARP_DSTORAGE_CACHE_GB`; 0 = none).

When one does not fit any more, the log says so once and no others are taken in that run. An update of the game leaves behind what was made from its old
files, which nobody asks for again. So a store with less than an eighth free looks at the start, by one name for each file, which of them the game still
has with that size and time; if less than half of the bytes are of such files, both files start anew.

## Upscalers

The engine draws the world smaller than the screen and has two ways to the large picture. Its own upscaler (`LARP_PC_SCALE` says how large it draws for
that) is the usual one. The other is AMD's library on the smaller console: the engine makes an upscaler of it, asks it where in the pixels to draw, and
hands over everything an upscaler wants in one call. That library is only on the console, so its four functions are ours (`src/upscaler/`), with NVIDIA's
DLSS behind them, and the engine goes that way only when the player wants one of ours and the card has it (`engine/upscaler.rs`).

| setting | |
|---|---|
| `upscaler = dlss` (`LARP_UPSCALER`) | DLSS super resolution. `off`, which is also the default: the engine's own. (`fsr` and `xess` are not here yet: the log and the menu say so.) |
| `upscaler_mode` (`LARP_UPSCALER_SCALE`) | the part of the output's width and height that is drawn: `performance` 0.5 (the default), `balanced` 0.58, `quality` 0.67, `ultra quality` 0.77, `ultra performance` 0.33; `native` draws all of it, which is DLAA (the menu says `native (DLAA)`) |
| `ray_reconstruction = on` (`LARP_RR`) | with `upscaler = dlss`: NVIDIA's Ray Reconstruction makes the picture in DLSS's place ("Ray Reconstruction"). `off` is the default |

| switch, for tests | |
|---|---|
| `LARP_DLSS_PATH=<folder>` | where `nvngx_dlss.dll` is, and `nvngx_dlssd.dll` for Ray Reconstruction. Without it: the folder `dlss` beside the program, where `scripts/get-runtimes.ps1` puts them |
| `LARP_DLSS_PRESET=<letter or number>` | which of NVIDIA's models; M without it, `default` leaves it to the driver |
| `LARP_DLSS_AUTO_EXPOSURE=1` | DLSS looks for the exposure itself, as the engine asks for. Without it, it does not. (It was first taken for the cause of squares in the sun's shadows, and is not) |
| `LARP_DLSS_RR_PRESET=<letter or number>` | the same for Ray Reconstruction (D, E or F); F without it |
| `LARP_DLSS_LOG=1`, `=2` | what NVIDIA's library says itself goes into the log |
| `LARP_PC_RENDER_TIMES=1` | the card's clock (PC_RENDER.md) has DLSS as a kind of its own, `the upscaler` |

**Both settings change while the game runs.** The engine takes them when it makes its pictures anew, as it does after a change of its own settings; a
change of ours asks for that where a frame begins on the thread that draws. Between two such moments the engine always gets the same answer.

**What DLSS reads**, all of it from that one call: the drawn colours before the tone curve (the high range), depth (the near at one), the motion of the
drawn picture in its pixels, the exposure (a texture of one pixel, and what the colours were multiplied with), the place within the pixels, and whether
the picture has nothing to do with the one before. The mask for what cannot be told by motion is not used yet. It works in a list of ours in the engine's
place; the pictures lie at home for it, and the output is one that shaders write (`render/hooks_upscale.rs`).

**DLSS stays** when the engine ends its upscaler and makes the next, which it does with every loading screen: making it takes a second or two. It goes
once another size or the engine's own is wanted, and the card is through with every list it was in.

If there is none (another card, an old driver, no `nvngx_dlss.dll`), the log says why and the engine does it itself; the menu does not take the choice.

If sixty pictures one after the other cannot be made, the engine does it itself from then on. The log's lines begin with `the upscaler:`: what DLSS is
there, what the engine hands over the first time, every one that is made, and now and then how many pictures there were, how many of them without the one
before in mind, and how many were not made.

The test `dlss_makes_a_large_picture_of_small_ones` runs it on a card without the game (`render/upscale_tests.rs` says how).

(From larp's `dlss.rs`, on the branch `prior-base`: GPL-3.0-or-later. gamingwithhomie found when DLSS has to forget what was before, ZerefDragnee1l that
no number may reach it that is none.)

### Ray Reconstruction

It makes the picture large as DLSS does, and also takes the noise out of what rays lit in it: reflections, shadows, the light that comes off things. For
that it has to know the surfaces. It is asked for with `ray_reconstruction = on`, and is there only while DLSS is. `PLAY.cmd` asks for it at every start. It has to be on when the game starts: what the engine traces for it, and with
which programs, is settled then. Switched off while the game runs, DLSS makes the pictures; switched on in a run that began without it, it counts from the next start.
`nvngx_dlssd.dll` belongs into the folder `dlss` too (`PLAY.cmd` fetches it with NVIDIA's other files; `scripts/get-runtimes.ps1 -Components DLSSRR`).

It is Fidelity's, made anew here from 808squigg's branch for Hustler (GPL-3.0-or-later).

| it reads besides | from |
|---|---|
| the colour of the surface without light, its direction, its roughness, how much it reflects | the pictures the engine draws what is solid into: six at once with depth, told by their formats (`render/rr/gbuffer.rs`). `render/rr/guides.rs` with `shaders/rr_guides.hlsl` makes of them what NVIDIA's model reads, right before the picture is made large |
| reflections and the sun's shadows as they were traced | the engine's programs that clean them of noise hand them on as they are. Those programs are Fidelity's: some written by hand (`shaders/fidelity`), the others translated on this PC from the game's own (`crates/fidelity-shader`), and only in a run that has Ray Reconstruction (`render/fidelity`) |
| how far reflected rays went, and how what they show moves | copies behind the reflections' last pass (`render/rr/hit.rs`, `objects.rs`) |
| water, glass, wet surfaces, the light under skin | `render/rr/layers.rs`, `finish.rs`, `skin.rs` |
| the camera | the engine's record of it (`render/rr/camera.rs`) |

**DLSS stands in** for every picture of which the surfaces are missing, in menus for example. If Ray Reconstruction refuses 30 pictures one after the other, DLSS makes
the rest of the run. The log's line for the upscaler counts the pictures of both and says why DLSS stood in last.

**The first start with it on** meets the game's programs that are translated for it, and keeps them; only the starts after that have all of them before play.

**It has been tested on a card without the game (RTX 4090), and has still to be looked at in it.**

`LARP_PC_RENDER_FIDELITY=0` leaves all programs the pack's, a list of hashes those alone. `LARP_RR_RAW_REFLECTIONS=off` leaves the game's own cleaning of the reflections in.

**What it costs in time:** (measured with the version before this one) on an RTX 5080 in the city, to 3840x2160, 3.2 ms of the card's time from 1920x1088 (DLSS: 1.8), 4.8 from 2560x1440 and 9.7 at full
size.

**What it costs in detail:** light that changes within a few pixels is noise to the model, so very fine shadows may go too; in the game at noon those of
leaves, cables and a traffic light were still there, a little softer in places. On an RTX 5080 (model F, from 1920x1088 to 3840x2160, and 1920x1080 at
full size), waves of 6 pixels in the light were gone at both, where DLSS kept nine tenths of them at the first. In the surface's own colour half of them
stayed at the first and all of them at full size. Waves of 24 pixels stayed in both. The tests `ray_reconstruction_takes_the_noise_out` and
`ray_reconstruction_keeps_what_is_not_noise` say so on a card without the game (`render/upscale_tests.rs`).

## The window

`system/window.rs`. The engine makes one window and asks for its messages once a frame, on the same thread. The window is made here: over the whole
screen it is on, or an ordinary one with an edge; Alt+Enter changes that, and it follows to another screen, or to another size of its own, also if that
changed while it was minimised. A wish to close it ends the game. Keys and the mouse go to the input side first.

Another thread of the engine's ends the game when the first one has not come by for half a minute. Windows holds that thread for as long as a menu of the
window is open or somebody holds its title or an edge. So none of the ways to such a menu opens one, and while the window is moved a timer says for the
thread that it goes on.

Before the game's window there may be a small one, while graphics programs are compiled (PC_RENDER.md, "Pipelines before play"). It stays until the game's
is in front.

## The end

`system/ending.rs`. However the game ends, three things happen in this order: the engine is told that it is put aside (it has a routine for that,
which gets a second), saves on their way go to disk (eight seconds at the most), gamepads stop shaking. Then the process goes at once, with all threads as they
are. Nothing is taken down, for everything runs until the last moment. A game that begins anew starts the same program with the new arguments.

If the card stops answering, what is known of it is written down and the game ends (`render/crash.rs`). The game's own reporter of crashes would send
them away; it is kept and never called.

A crash is written down first; then the same is done as far as it goes, by a thread of its own that is waited for four seconds: whoever crashed may hold
what the others need. When the game has made no progress for half a minute, a thread of the engine's ends it by a crash on purpose (it writes to address
nought at `+0x2215C35` or `+0x2215DA9`). Of such a crash the log says where every thread is (`larp_loader::dump_stacks`).

**Exit Game** (`system/exit_game.rs`). The title has the whole way to quit, but shows it on no console. With the switch the pause menu's Game page has the
item; the game asks first and then ends as above.

| Switch | |
|---|---|
| `LARP_EXIT_GAME=1` | the item is there whenever the game can be saved. Off by default; on trial until the end of January 2027: by then it is the default or gone |
`LARP_ON_TOP=1` keeps the game's window above all others for the whole run (`system/on_top.rs`), for measuring; the benchmark sets it. Off otherwise: Alt+Tab is
the player's. It goes when the present says by itself that something lies over it, or on 31 March 2027.

## Threads

`system/threads.rs`. The engine lays its threads out for fourteen processors of the console. Here Windows says where they run; only their importance is
passed on, a little lower where there are few processors. What the engine's arithmetic counts on is kept on every thread: numbers next to nothing are
nothing. The process asks for waits as short as a millisecond, for its own pixels, for full speed behind other windows, and that the screen stays on.

## The network

`system/network.rs`. None. What the game would send are reports about crashes and about how it is played. Sockets, connections and requests answer with an
error; names are answered only as far as this computer knows them by itself.

## Layouts of textures

`system/layouts.rs`. The textures in the game's files, and those its processor writes, lie in the order they were made in. The engine asks a library
for that order: which one, how large, where each level begins. That is arithmetic about the game's data (`larp_formats::texture`), answered in the form
the engine reads. The card's own textures have nothing to do with it.

It goes both ways: the game lays rows into a texture (`laid_out`), and takes a level out of one (`taken_out`). It does that when the card has worked out
where the water of a river goes, for whatever swims in it: 64 by 64 texels at a time. (Until 12-23 it was told that there was no such function, and what
swims in a river heard of no current.) The four questions it was never seen to ask have no answer yet; the log says which one if it does.

## Films

`system/movies.rs`. A library that comes with the game plays them. It is the processor's code alone. It is mapped beside the program and gets what it
asks for from Windows, its memory from the engine's heap, and its threads from us.

## Input

`crates/hustler-input`. Ten functions of the engine's, one level above the console's library, are ours: they give it one pad, which all pads, keys and
the mouse are together, and the keyboard, all read once as a frame begins. Pads come through XInput, Sony's directly (triggers, light bar, touch pad,
feel). A report to one of those that did not go out is sent again: it may be the one that stops the motors. With several pads all of them play, and
the one used last shakes. Keys and mouse follow `bindings.ini`; where the game can take them as they are (the camera, menus, the map, driving), it gets
them so. F5 to F10 are the program's own keys, and the menu gives them to no action. With the mouse's buttons swapped in Windows they are swapped here.

What the player wrote into `bindings.ini` is theirs. A line that is not understood is left out by itself, and the panel (F10) says which. A file that
cannot be read is played without, never written to, and counts as soon as it can be. Another text takes its place only as a whole and once it is on
disk. "All as it was in the beginning" keeps what was there as `bindings.ini.old`.

**The game's menus.** The mouse there is Darner's (`menumouse.rs`, `mouselook.rs`). Two switches add to it. The title's screens are looked at on the
thread that has them (`uiscreens.rs`): for the tabs in the frame after a click, for what is pointed at in the frames in which the mouse has moved on a menu.

| Switch | |
|---|---|
| `LARP_MENU_TABS=1` | the pictures of buttons beside a menu's tabs follow what the player uses, as all others do, and a click on a tab goes straight to it (`menutabs.rs`, `larp-game/src/prompts/hook.rs`). Off by default; on trial until the end of January 2027: by then it is the default or gone |
| `LARP_MENU_HOVER=1` | what the mouse points at is selected, one click presses it (`menuhover.rs`, after Darner's). The arrows of a value, the title's own bars (click or drag) and the prompts at the foot (Back, Apply; *Restore All* held) take the mouse too (`menuprompts.rs`); the bars and the prompts only with `LARP_NATIVE_PC_CONFIG=1`, whose hooks they use. In place of the older hover, which the menus hardly ever ran. Off by default; on trial until the end of January 2027: by then it is the default or gone |

## Sound

`crates/hustler-sound`. The engine mixes on the processor and plays through Windows by itself. Three things it had left to hardware are ours, on three
threads at the mixer's importance: its waves (XMA2), its streams (Opus), its reverb. The mixer never waits for a decoder; when a voice is about to fall
silent it decodes a frame itself. Every ten seconds the log says how many voices began, and how often something was late.

The engine plays on the output Windows names, if that has spatial sound (`endpoint.rs`). If it has none, or another program has it for itself, the others
are tried, each also in plain stereo. The engine looks again only when Windows reports another output, so somebody here tells it to, every two seconds
while there is no sound at all, and when the right output can be had again.

## What nobody has

`system/absent.rs`. A few functions the program names and never needs, or only for tools and reports: the console's library for requests over the
network, the console's memory by its pages. Each has a stand-in that answers with an error, and the log says
once which was called:

    the game calls <name>, which there is none of

## Memory written after it was given back

`LARP_PC_HEAP_CHECK=1` (`system/heap_check.rs`) sets a trap for a mistake that shows only much later, elsewhere: blocks the game gives back to its main
heap are filled with a pattern and kept for a while. One that is not as it was filled when its time is over was written to by somebody who had no
business there any more; the log says what was written, when, and who had given the block back. It costs some speed.

`LARP_PC_HEAP_CHECK=2` (`system/heap_watch.rs`) is the other trap, one that changes nothing of what the game does: it writes down who took each small
block of the heaps and who gave it back, and looks at a block whenever it changes hands. A free block's first word says where the next free one is; a
single write into a block that was given back therefore breaks the list, and what crashes is whoever comes two blocks later. The watch tells a block
that was written to after it had been given back, one that is given back twice and one that is handed out twice, each with everybody who had to do with
it (`+…` in the game, `ours+…` in our library) and with the block before it. (It found what "Memory the card is shown where it lies" tells: a block that two
threads had though nobody had given it back.) It is for the mistakes that need the memory to be used again at once, which the first trap prevents.
When the program crashes, the report shows the words the registers point at (addresses in the program by their place, which names an object's class),
and with this trap whose the memory is.

## What the launcher reads

When a session has ended, the player's launcher goes through its log and shows which version ran, as which console, how fast it was, where it was held up
and whether the card was lost. It looks for the words of the programs it was made for, so some lines are there for it (`src/session.rs`): the console,
the folder of the saves, the sum of the program's file, the settings and the driver's room for programs at the start, each without a time in front; and
every five seconds how long frames took, how many draws they had and how much of the card's memory is in use, under the name `larp_gpu::host`. Their words
have to stay as they are. Everything else in the log says it in its own.

## Checks

| | |
|---|---|
| Unit tests | `cargo test -p hustler-pc --lib system::`, `settings::`, `engine::`, `start::`, `move_in::`; `cargo test -p hustler-input -p hustler-sound` |
| Input's places against the exe | `HUSTLER_TEST_PROGRAM=<exe>`, `cargo test -p hustler-input program_tests -- --ignored` |
| The table against the exe | `HUSTLER_TEST_PROGRAM=<exe>`, `--ignored the_table_is_the_programs` |
| The program made from the exe | the same, `--ignored the_games_exe_becomes` |
| The saves' files | `HUSTLER_TEST_SAVES=<a copy of a configuration's folder>`, `--ignored the_saves_there_are` |
| The imports against the exe | `HUSTLER_TEST_PROGRAM=<exe>`, `--ignored the_program_asks_for` |
| Descriptors against the engine's own function | the same, `--ignored the_engine_reads_a_word` |
| Every file of the game's | `HUSTLER_TEST_GAME=<its folder>`, `--ignored the_games_own_files` |
| Textures kept by earlier versions | also `HUSTLER_TEST_UNPACKED=<cache>/dstorage`, `--ignored earlier_versions_kept` |
| What is in the program | `cargo tree -p hustler-game`: no `larp-gpu`, `larp-hle`, `larp-shader` |
| In the game | `build_own.sh <branch> <tag>`, `render_run.ps1 -Own -More 'LARP_PC_HEAP_CHECK=1'`, on a copy of the saves |
