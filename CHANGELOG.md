# Changelog

## build 55 - 2026-12-30
- Fix the Discord Vanity checker getting stuck at multi-minute delays after a rate limit

## build 54 - 2026-12-25
- Smoothed out the result and activity lists across every platform: new names now drip in steadily instead of popping in all at once, with the list easing down to follow them. A big backlog is still shown all at once instead of trickling forever.

## build 53 - 2026-12-25
- Add Chess.com username checking
- Add a standalone username generator
- Remove Test mode (the Generator covers the same need)
- Remove Roblox Community name checking

## build 52 - 2026-12-24
- Add Roblox Community name checking

## build 51 - 2026-12-24
- Remove the Claude handle checker

## build 50 - 2026-12-23
- Add Claude handle checking as a new platform

## build 49 - 2026-12-23
- Animate each newly checked name dropping into place

## build 48 - 2026-12-23
- Move Discord Vanity below Discord in the platform list

## build 47 - 2026-12-23
- Add X and Discord Vanity URL checking

## build 46 - 2026-12-23
- Fix missing Scan icons, pin back button layout

## build 45 - 2026-12-23
- Plain white list text, align platform and nav list text

## build 44 - 2026-12-23
- Align platform list style with the nav list

## build 43 - 2026-12-23
- Match platform list to settings style, drop Reset layout, smooth transitions

## build 42 - 2026-12-23
- Hard window border - only the middle column scrolls

## build 41 - 2026-12-23
- Scan button and settings gear share a row, fix sidebar page list gap

## build 40 - 2026-12-23
- Platform list swaps for its own pages, fix scan button overlap

## build 39 - 2026-12-22
- Platform tabs turn into their own settings in the sidebar

## build 38 - 2026-12-22
- Pin the scan button and settings gear to the sidebar's bottom left

## build 37 - 2026-12-22
- Base screen with the spinning logo; platforms open one combined settings page

## build 36 - 2026-12-22
- Real 3D logo spinning in the title bar, instant pop-in for live results

## build 35 - 2026-12-22
- Spinning heartagram, outlined tabs, list-style Personalization

## build 34 - 2026-12-22
- Bigger window for now

## build 33 - 2026-12-22
- Fully transparent panels, window no longer resizes

## build 32 - 2026-12-22
- Dimmed background image, corner-only resize, one shared panel color

## build 31 - 2026-12-22
- Tabs always in the same spot, every platform

## build 30 - 2026-12-22
- Sidebar and results panel now run the full window height, edge to edge

## build 29 - 2026-12-22
- Results now stand in a fixed panel on the right, always visible; removed the top bar (controls moved into the sidebar, logo now tops the results panel); switched from cyan to a black/white/gray theme

## build 28 - 2026-12-22
- CMD-style terminal redesign: left panel platform switcher, merged newest-first results, cyan accent theme, real platform logos, and fixes for a few username-generation edge cases

## build 27 - 2026-12-22
- New: PSN online ID checker - no sign-in needed, uses Sony's own account-creation check directly - same word search (Must contain / Real words / Word builder / Describe) as Riot/Xbox

## build 26 - 2026-12-22
- Fix: Xbox sign-in could fail with a generic error because the token exchange was missing the scope field

## build 25 - 2026-12-22
- Fix: Xbox sign-in was rejecting a valid code due to a double percent-encoding bug

## build 24 - 2026-12-22
- New: Xbox gamertag checker, signing in with Microsoft since Xbox has no public availability check - same word search (Must contain / Real words / Word builder / Describe) as Riot

## build 23 - 2026-12-22
- Riot checker: search for words (Must contain / Real words / Word builder / Describe), same as the other apps; also fixes those cards never updating on the TikTok page

## build 22 - 2026-12-22
- Added a Riot username+tag checker (official Riot account API, needs a free Riot Developer API key)

## build 21 - 2026-12-17
- Added a TikTok username checker (unofficial, checks the public profile page since TikTok has no signup API)

## build 20 - 2026-12-15
- Added a Minecraft username checker as its own app, with full Scan/Search parity and its own separate webhook

## build 19 - 2026-12-15
- Roblox: Scan/Search parity with Discord, and its own separate webhook settings

## build 18 - 2026-12-15
- Fixed a bug where the Roblox checker reported taken usernames as available

## build 17 - 2026-12-15
- Added Roblox username checker as its own app (waffle icon app switcher), moved Graveyard/Stats into Personalization, removed the Claim feature

## build 16 - 2026-12-14
- Added a batch of UX polish and features: Results search/export/Graveyard, a one-click Claim button, Stats and Changelog pages, drag-reorder accounts, confirm+undo on clearing finds, per-event sounds, tunable rating weights, and the re-enabled accent picker.

## build 15 - 2026-12-14
- Added phone push notifications (ntfy.sh) for found names - no account needed, just a shared topic name.

## build 14 - 2026-12-14
- Removed Auto React: Discord's own anti-automation detection was shutting down accounts that used it.

## build 13 - 2026-12-14
- Fixed Auto React: the Gateway connection was missing required WebSocket handshake headers.

## build 12 - 2026-12-14
- Page icons moved into the top bar (icon-only, hover for the name); the Pro Tool wordmark is gone.

## build 11 - 2026-12-14
- New main menu replaces the sidebar, with Back/Forward buttons. Auto React gets a Discord-style emoji picker. Saved accounts are now named after their real username.

## build 10 - 2026-12-14
- Auto React: pick an emoji and an account, and it reacts to every message that account sends, anywhere.

## build 9 - 2026-12-12
- A waffle menu next to the sidebar toggle, for more apps coming later. Nothing in it yet.

## build 8 - 2026-12-12
- New app icon, sized to match your other apps. Shortcuts and the exe files now show it too.

## build 7 - 2026-12-12
- Setup now deletes itself after it installs or repairs Pro Tool, so it doesn't stay in your Downloads.

## build 6 - 2026-12-12
- Pro Tool Rust now comes as one download: ProToolSetup.exe. Updates install from it too.

## build 5 - 2026-12-12
- The logo's parallax now follows your mouse across the whole screen and glides more smoothly.

## build 4 - 2026-12-12
- See-through windows with the Pro Tool logo slowly turning in the background, with a subtle parallax that follows your mouse.

## build 3 - 2026-12-12
- Runs on any Windows 10 or 11 PC without installing anything else (the Visual C++ runtime is now built in).

## build 2 - 2026-12-12
- First release of Pro Tool rebuilt in Rust: a much smaller, faster download with the same look and the same data files.

