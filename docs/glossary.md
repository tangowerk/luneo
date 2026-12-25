# Glossary

What things are called in luneo: in its texts, its documentation and when talking about it. One word for one thing.
A new term goes in here first; one that isn't used any more moves to the last section.

## On the screen
| Term | Meaning |
|---|---|
| **monitor** | An output: a screen, a network display, a TV set through Beam |
| **frame** | luneo's column at the left edge of every monitor, always there except in fullscreen: clock, status chips, agent dots, gauges, app list, background apps, music, notifications |
| **app list** | The part of the frame that lists every app, the same on all monitors |
| **gauges** | Half circles under the clock: CPU, RAM, GPU |
| **limits** | What an agent's subscription has left (5 hours, week), at the top of the Agents window |
| **notes** | Markdown texts of a directory (written at a terminal there), an app or neither; the Notes window has all, the Notes status chip those of the app in front |
| **task** | A box in a note that isn't ticked, with or without a date (`@2026-12-28 10:00`); the Notes window shows those of all notes together |
| **reminder** | The notification for a task: at its time, or once in the morning for all of the day |
| **inbox** | The folder of notes that belong to no directory or app |
| **trash** | Deleted notes, kept for 30 days or until it is emptied ("Empty the trash…") |
| **quick note** | The small popup of Super+N |
| **browser controls** | The symbols in the entry of the website app in front: back, forward, reload, bookmark, address, tabs |
| **status chips** | The row of symbols under the frame's clock: System menu, audio, network, Bluetooth, battery, a download, Notes, Copy, Paste |
| **app area** | The rest of the monitor, beside the frame: here apps show |
| **panel** | The large popup from the top of the app area: search, often used apps, recent files, waiting agents, notifications (Super, Super+Space) |
| **popup** | A small element for a moment, over an app: emoji, clipboard history, an address, an approval |
| **toast** | A notification that shows for a few seconds at the top right |

## Apps
| Term | Meaning |
|---|---|
| **app** | A main window with a place in the app list, also a browser tab or a group of tabs. Not its dialogs |
| **place** | An app's fixed number in the app list (Super+1…9) |
| **view** | What a monitor's app area shows: one app, two, or none. Never short for an agent view |
| **dual view** | A view with two apps side by side, with a divider between them |
| **stage** | All apps with their places and the views of all monitors, taken together |
| **hidden** | An app that runs and is in no view |
| **floating** | An app or dialog that lies over the view instead of filling it |
| **background app** | A program without a window but with a tray icon, listed under the app list |
| **luneo app** | An app that is part of luneo: Setup, Audio, Themes, Chats … |
| **feature** | A part of luneo that Setup → Features turns on and off. Most bring a luneo app (Chats, Music); some have no window and are no app (Dictation, Beam). In the code its folder is `apps/NAME/` and its settings are `[app.NAME]` |

## Agents and AI
| Term | Meaning |
|---|---|
| **the AI** | luneo's own assistant, in its window (Super+I). "AI" in German too |
| **agent** | A program with an AI of its own that works for the user, mostly a coding agent (Claude Code, Codex …) |
| **session** | One running conversation of a coding agent, in its terminal |
| **agent dots** | The marks in the frame: which sessions work, which wait |
| **agent view** | The small window in which an agent shows or asks the user something. Always with "agent"; only the command (`luneo view`) and the MCP tool (`view`) are called `view` alone |
| **grant** | The user's permission for an agent to see or use the desktop. It has a scope and ends |
| **approval** | The user's yes to one single action, asked in a popup |
| **agent pill** | The row in the frame that names agents with a grant on the user's monitors |
| **test monitor** | An agent's own monitor, which the user doesn't see |
| **mirror** | The window that shows a test monitor live |
| **kill switch** | Super+Ctrl+Esc: ends every grant at once |

## Programs
| Term | Meaning |
|---|---|
| **luneo-wm** | The compositor: windows, monitors, input |
| **luneod** | The daemon: frame, panel, notifications, settings, everything around the apps |
| **`luneo`** | The command line, also the MCP server (`luneo mcp`) |
| **service** | A program behind a feature that works without a window |
| **guest** | A luneo inside a window nobody sees, for tests |

## No longer used
| Term | Instead |
|---|---|
| start page | Gone since 2026-12-22: **panel** |
| status line (luneo's) | Gone since 2026-12-20: **frame**, **status chips**. Claude Code has a status line of its own |
| luneo frame | **frame** |
| optional app | **feature** |
| card, card area | **app area** |
| workspace, island, map | **stage**, **view**, **place** |
| lane, agent lane | **session** |
| window pill, window header | Gone: the app list names the apps |

Older design notes in this folder keep the words of their day.
