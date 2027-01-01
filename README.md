<div align="center">
  <img src="docs/icon.svg" alt="LiveDesk icon: two windows, each with a mouse pointer of its own" width="120">
  <h1>LiveDesk</h1>
  <p><strong>Skydive, but for Claude: its own mouse and keyboard on your Windows PC.</strong></p>
  <p>Claude clicks, types and reads in one window while you go on working in another.<br>Your pointer doesn't move and your window keeps the focus.</p>

  <p>
    <a href="https://github.com/Daniel-Geron/livedesk/releases/latest"><img src="https://img.shields.io/github/v/release/Daniel-Geron/livedesk?color=d97757&style=flat-square" alt="Latest release"></a>
    <a href="https://github.com/Daniel-Geron/livedesk/releases"><img src="https://img.shields.io/github/downloads/Daniel-Geron/livedesk/total?color=d97757&style=flat-square" alt="Downloads"></a>
    <img src="https://img.shields.io/badge/platform-Windows%2011-333?style=flat-square" alt="Windows 11">
    <img src="https://img.shields.io/badge/made%20with-Rust-333?style=flat-square&logo=rust" alt="Made with Rust">
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-333?style=flat-square" alt="License: MIT"></a>
  </p>

  <p>
    <a href="#get-it">Get it</a> ·
    <a href="#what-you-can-ask">What you can ask</a> ·
    <a href="#how-fast-it-is">Speed</a> ·
    <a href="#how-it-works">How it works</a> ·
    <a href="#privacy-and-safety">Privacy and safety</a> ·
    <a href="#limits">Limits</a>
  </p>
</div>

<p align="center">
  <img src="docs/demo.gif" alt="On the left, Claude's orange pointer fills in an expense report in Firefox and sends it. On the right, at the same time, someone writes a story in Notepad with their own mouse and keyboard." width="100%">
</p>
<p align="center"><sub>In real time. On the left, Claude does everything in a single call. On the right, you go on writing.</sub></p>

## Skydive, for Claude

[Skydive](https://help.openai.com/en/articles/20001745-using-skydive-on-mac-and-windows) lets ChatGPT use your computer with a cursor of its own. LiveDesk brings that idea to Claude, with one big difference: **you can keep working at the same time.** Moving your mouse or typing can pause Skydive. With LiveDesk there are two focused windows at once: yours listens to you, and Claude's listens to Claude.

What Skydive has and LiveDesk doesn't: you can talk to it out loud, and it watches the screen all the time. Claude looks at pictures and reads text, so LiveDesk isn't made for anything that needs quick reactions, like games.

## What it does

- 🖱️ **Two mice, two keyboards.** Claude's window can be behind yours, covered or minimized. You won't notice, unless you want to watch
- 🟠 **You can see what it's doing.** Claude's mouse is an orange arrow, with a ring at every click. It never covers a window of yours, and your own clicks go right through it
- ⚡ **Quick.** Claude does a whole way through a program in one go, instead of thinking again after every click
- 📖 **Reads whole pages at once**, as text, also what's further down and inside embedded pages
- 🔑 **Your own programs, signed in as you are:** your browser, Explorer, Notepad, Terminal and most others. No separate browser and no extension
- ✋ **You come first.** Click into Claude's window, and Claude stops. If a program jumps to the front because of something Claude did, you get your own window back within a few hundredths of a second
- 🪶 **One small exe.** 1.3 MB, no installer and no drivers. It only runs while Claude does

<p align="center">
  <img src="docs/pointer.gif" alt="Claude's orange pointer clicks through the lessons of a test course, with a ring at every click" width="640">
</p>

## Get it

You need **Windows 11** and Claude. LiveDesk is an [MCP server](https://modelcontextprotocol.io), so it works with [just Claude](#just-claude) (Claude Code or the Claude desktop app) and in [T3 Code](#t3-code).

### 1. Download it

Paste this into PowerShell:

```powershell
$to = "$env:LOCALAPPDATA\Programs\livedesk"
New-Item -ItemType Directory -Force $to | Out-Null
curl.exe -fLo "$to\livedesk.exe" https://github.com/Daniel-Geron/livedesk/releases/latest/download/livedesk.exe
```

Or take `livedesk.exe` from the [latest release](https://github.com/Daniel-Geron/livedesk/releases/latest) and put it in a folder where it can stay.

### 2. Add it to Claude or T3 Code

#### Just Claude

**Claude Code**, on the command line or in the Code tab of the desktop app. Paste this into PowerShell:

```powershell
claude mcp add --scope user livedesk "$env:LOCALAPPDATA\Programs\livedesk\livedesk.exe"
```

**The Claude desktop app**, for normal chats. Open **Settings → Developer → Edit Config** and add this to the file, with your own Windows user name in the path. Then quit Claude completely and open it again.

```json
{
  "mcpServers": {
    "livedesk": {
      "command": "C:\\Users\\YOUR-NAME\\AppData\\Local\\Programs\\livedesk\\livedesk.exe"
    }
  }
}
```

#### T3 Code

Open **Settings → Tools → MCP servers** and click **Add server**:

- **Name:** `livedesk`
- **Command:** `C:\Users\YOUR-NAME\AppData\Local\Programs\livedesk\livedesk.exe`

Every new thread has it from then on.

### 3. Add the skill

Recommended, for Claude Code and T3 Code. It teaches Claude to do many steps in one call, to stay out of your way, and what to do when something doesn't work.

```powershell
$skill = "$env:USERPROFILE\.claude\skills\livedesk"
New-Item -ItemType Directory -Force $skill | Out-Null
curl.exe -fLo "$skill\SKILL.md" https://raw.githubusercontent.com/Daniel-Geron/livedesk/main/skills/livedesk/SKILL.md
```

That's it. Start a new session and say *"with livedesk"*.

> [!TIP]
> Claude Code can do all of this for you. Just tell it: *Install https://github.com/Daniel-Geron/livedesk for me, with its skill.*

<details>
<summary><b>Is the download genuine?</b></summary>
<br>

The exe isn't code-signed, so Windows may warn you the first time. GitHub itself builds it from the source you see here and signs a proof of that, which you can check with the [GitHub CLI](https://cli.github.com):

```powershell
gh attestation verify "$env:LOCALAPPDATA\Programs\livedesk\livedesk.exe" --repo Daniel-Geron/livedesk
```

Its SHA-256 is in the notes of every release.

</details>

<details>
<summary><b>Updating, hiding the arrow, removing it</b></summary>
<br>

- **Update:** close Claude and T3 Code, which keep the exe open, and do step 1 again.
- **Hide the arrow:** start LiveDesk with `--no-pointer`.
  - Claude Code: remove it as below, then `claude mcp add --scope user livedesk '--' "$env:LOCALAPPDATA\Programs\livedesk\livedesk.exe" --no-pointer`
  - Claude desktop app: add a comma after the command's line, and below it `"args": ["--no-pointer"]`
  - T3 Code: add it as an argument of the server
- **Remove it:** run `claude mcp remove --scope user livedesk`, or take it out of the settings where you added it. Then delete the folders `%LOCALAPPDATA%\Programs\livedesk` and `%USERPROFILE%\.claude\skills\livedesk`.

</details>

## What you can ask

- *"Look at my Firefox window with livedesk. Why does this error come up?"*
- *"Go through all the lessons of the course I have open, and write me a summary."*
- *"Fill in this form with the numbers from expenses.csv, but don't send it yet."*
- *"Find the setting that turns off the start-up sound, and switch it off."*
- *"Watch the installer in the background and tell me when it's done."*

## How fast it is

Going through a test course of 12 lessons:

| | Calls | Time |
|---|---|---|
| A picture after every step | 48 | about 3½ minutes |
| The same pictures, many in one call | 6 | about 65 seconds |
| Reading the text instead | 2 | about 25 seconds |

<sub>Measured in a virtual machine, plus 3.3 seconds a call for Claude's own thinking.</sub>

A click takes about half a second, including the picture of what it did. Nearly all the rest is the way back and forth between Claude and your PC, so LiveDesk lets Claude send a whole list of steps at once:

```json
{"window": "firefox course", "steps": [
  {"click": "Lesson 2"}, {"wait_for": "Lesson 2 of 12"}, {"read": true},
  {"click": "Next"}, {"wait_for": "Lesson 3 of 12"}, {"read": true}
]}
```

## The tools Claude gets

| Tool | |
|---|---|
| `windows` | The open windows |
| `open` | Starts a program, or opens a file, a folder or a web page, behind your windows |
| `look` | A picture of a window, or of a part of it, larger. With `controls` also its buttons, fields and texts |
| `read` | The whole text of a page or document, also what's out of view |
| `act` | A list of steps: click, type, set (a field or a slider), key, scroll, drag, hover, wait, wait for a text, look, read. Then the new picture, once the window is quiet |
| `watch` | Several pictures over time, starting with what happened since the last one |

## How it works

<p align="center">
  <img src="docs/how-it-works.svg" alt="Your mouse and keyboard go to your window, as always. Claude sends steps to LiveDesk, which clicks and types straight in Claude's window and sends back pictures and text." width="820">
</p>

Every program thread in Windows has its own active window, focus and key state. LiveDesk gives Claude's window the focus inside its own thread only, and sends clicks and keys straight to it. Your mouse, your keyboard and the window in front never come into it.

Pictures come from Windows' own screen capture (Windows.Graphics.Capture), which also sees windows that are covered. The names of buttons and fields come from UI Automation, the same thing screen readers use. Before Claude clicks on a name, LiveDesk scrolls it into view and looks for a spot on it that nothing else covers. What Claude opens is started by Explorer, like from the Start menu, so it has no right to come to the front.

It's a single Rust program without a framework: about 6,200 lines in [`src`](src).

## Privacy and safety

- **LiveDesk doesn't use the internet and saves nothing.** But what Claude looks at or reads goes to Claude, like everything else you show it. Claude can look at any open window, so close what it shouldn't see.
- **It works in your real programs, with your real accounts.** Claude asks before it uses a tool, unless your settings let it go ahead without asking. Watch it when something gets sent, bought, deleted or published.
- **Web pages can try to trick an AI** with text that's written to give it orders. Keep an eye on the orange arrow on pages you don't trust.
- **It doesn't record what you type.** To notice that you're switching windows, it listens for mouse clicks and a few keys (Enter, Ctrl, Alt, Windows, Print Screen) while Claude is working, and up to half a minute after. Of your other keys it only knows when you last pressed one, not which.
- **Passwords:** what's in a password field is left out of the text Claude gets.
- **No drivers, no keyboard hooks,** and nothing is injected into other programs. Programs that run as administrator can only be looked at.

## Limits

- Claude sees pictures, not video, and has to think between them.
- **Two windows of the same program share one keyboard focus.** While you're in another window of the same Firefox, Claude can click, fill in fields, scroll, reload, go back and forward and change tabs in its own, but not type or press Enter. In other programs it can press buttons, fill in fields and scroll then.
- Menus, drop-downs and new windows that Claude opens can be seen on your screen while they're open.
- Programs that can't start minimized, like browsers, Notepad and Store apps, can be seen for a few hundredths of a second before they go behind your windows. If you're in the same browser, its new window even is in front for that long. LiveDesk first waits for a pause in your typing, but for 6 seconds at most.
- You and Claude share one clipboard.
- Dragging files or links, and drawing in Paint and other WinUI programs, only work with the real mouse.
- Hovering lasts in Firefox, and in Chrome, Edge and programs built on them while you're in another program. Most others forget it at once.
- LiveDesk keeps programs from blinking in the taskbar because of Claude. But one that isn't pinned there and has only one window can still blink for a few seconds when Claude opens a dialog in it.
- A few programs go by where your real pointer is and ignore Claude's clicks, like the grid in Character Map. The keyboard works there.
- Store apps like Settings take clicks, scrolling and filled-in fields, but no typing or shortcuts.
- Only Firefox says when it's loading a page. In other browsers, Claude has to wait for a text that only the new page has.
- Browsers stop drawing when they're completely covered. LiveDesk moves them by a pixel or so to a spot where they count as visible, and back afterwards. On a single monitor that's full of other windows there is no such spot. Then the picture may be old, which it says, and a page's buttons and fields can't be found.

It's been tried with Firefox, Edge, Explorer, Notepad and Windows Terminal, and with Claude Code and T3 Code. Other programs and other MCP apps should work too. If something doesn't, please [open an issue](https://github.com/Daniel-Geron/livedesk/issues).

## Build it yourself

You need [Rust](https://rustup.rs) and the MSVC build tools (from Visual Studio, with "Desktop development with C++").

```powershell
git clone https://github.com/Daniel-Geron/livedesk
cd livedesk
powershell -ExecutionPolicy Bypass -File build.ps1        # makes target\release\livedesk.exe
powershell -ExecutionPolicy Bypass -File build.ps1 test   # runs the unit tests
```

## License

[MIT](LICENSE)

LiveDesk is an independent project. It isn't made, endorsed or supported by Anthropic or OpenAI. Claude belongs to Anthropic, and ChatGPT and Skydive belong to OpenAI.
