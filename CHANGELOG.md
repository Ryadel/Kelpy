# Changelog

Each release is on the [releases page](https://github.com/Ryadel/Kelpy/releases), with one executable per platform,
the install scripts and the signed checksums. Versions follow [Semantic Versioning](https://semver.org).

## 0.7.5 (unreleased)

Minion mode's console is clearer: access tokens and pairing codes have cards of their own, the instructions for an
AI agent come first, and the dialog that turns it on keeps its buttons in sight.

- **Minion console, Connect**: *Copy instructions for your agent* comes first, larger; then the *Minion URL* and the
  certificate, with *Copy* and *Download* (its fingerprint shows under the pointer). The lines for Claude Code and
  Codex are gone: the instructions set up either client, and the wiki has them for a setup by hand.
- **Access tokens** (reusable) and **Pairing codes** (single use) are cards of their own, each with *Add new*, which
  opens a window that says what it makes and how to use it. A token is renewed or removed with a button on its row;
  *Show*, *Hide* and the others look like buttons. A pairing code shows when it expires; with none waiting, *None*.
- **Default token**: the access made on its own at the first start is now called *Default token*. One made by 0.7.3
  or 0.7.4 keeps its name, *Default*: the names already kept are never changed.
- **Manually confirm each client**, in place of *Confirm each new client*, in the Web UI, the terminal UI and the wiki.
- **Full trust on a client's row**: a *⚑ Full trust* button beside its System access and Approval mode, amber when on,
  in place of a switch on a line of its own.
- **The dialog that turns Minion mode on** is never taller than the window: its title, the firewall note and its
  buttons stay in sight while the rest scrolls. *Advanced* is in three parts, *Connection*, *Who gets in* and
  *Closing*, and the firewall note says when Minion mode closes.
- **Full trust's text**, shorter: every command issued by each client runs without asking, including SSH, the
  firewall, the network, boot files, reboots, removing packages, deleting files and files that may hold secrets.
- **Terminal UI**: the same names (*Access tokens*, *Minion URL*, *Manually confirm each client*), `n` renews a token,
  and a pairing code shows when it expires.

## 0.7.4 (2026-12-14)

Minion mode knows a client by its address and its access, whatever program it says it is, so an agent calling by
hand is no longer a new client; a client can upload a file of any kind, binary included, and place it with
`upload_file`; Minion mode starts in one click, and can give Full trust to every new client.

- **A Minion client is its address and its access**: the same access from the same address is one client, with one
  conversation, one approval and one Full trust, whatever program it says it is. An agent that calls by hand with
  curl or a script, under a name of its own, no longer shows as a new client: its row is marked *BY HAND*. Several
  programs sharing one access from one address are one client, and its row says so: give each an access of its own
  to keep them apart. Changes of name and the first call by hand are logged. The guide for agents asks them to call
  through their MCP client, or by hand under their client's own name.
- **Uploading files to a minion**: a client sends a file of any kind, binary included, with a `PUT` to `/upload` on the
  minion's address and its token, then places it with `upload_file`, approved like `write_file`: the file it replaces is
  backed up and keeps its permissions, or nothing is replaced; replacing a file too large to back up (over 20 MiB)
  always asks; *Restore* puts a file back byte for byte when it or the backup is not text, such as what an upload
  replaced; the copy is readable by Kelpy's account only until it takes the file's place; an upload still being sent
  stops when its client is disconnected; stopping it while it copies replaces nothing. A client's uploads hold at most
  16 files and 4 GiB at once, every client's 8 GiB, reserved before a byte is received. An upload is at most 2 GiB,
  waits an hour, is placed once and only by the client that sent it, and is written to `logs/remote.log` with its size
  and SHA-256. Kelpy's own model never gets this tool. The guide for agents explains how.
- **Minion mode in one click**: *Minion* at the top of the Web UI turns it on at once, as it was set the last time;
  *Minion mode…* in the menu opens the dialog that sets it up.
- **Full trust for every new client**: in the dialog that turns Minion mode on and under *New clients start with* in
  the console (`u` twice in the terminal UI): each client that comes in gets Full trust. Off by default, kept for the
  next starts once chosen, never from the command line.
- **Full trust's warning**: *Don't ask me again* skips it from then on.
- **Minion console**: the *MINION* pill's text sits on the baseline of *Kelpy* beside it.
- **Release check**: the install test on Linux and macOS waits for Kelpy's address, not only for `kelpy status` to
  succeed while Kelpy is starting.

## 0.7.3 (2026-12-12)

Minion mode gives each computer or person an access of its own, lets in a client with an access's token without
asking unless you choose to confirm each one, sets up an AI agent's computer once for every start, pairs a client
for now with a one-time code, and can give one client Full trust.

- **Named accesses**: each with its own token, added, renewed and removed in the console. Renewing or removing one
  drops only the clients that came in by it. They are kept in `data/minion-accesses.json`; the token of the versions
  before becomes the access *Default*, so the clients already set up keep connecting; its old file is then removed,
  so a token renewed or removed never comes back. A `minion-accesses.json` that cannot be read stops Minion mode
  from starting, with the reason.
- **Confirming each new client, by choice**: a client with an access's token is let in. *Confirm each new client*
  on an access, or for every access in the console or with `--minion-confirm-clients`, asks about each new client
  as before. *Default* keeps confirming, as the versions before did. `--minion-allow` lets clients in without being
  confirmed, never without a token.
- **Advanced start options in the Web UI**: the port, the connection (the minion's CA, your certificate, or this
  computer only for an SSH tunnel), other names of this computer, the address clients use, confirmation, the
  addresses let in without confirming and when Minion mode closes. Kept for the next start; the command line's
  options count instead, and are kept only when Minion mode starts with them: a start that fails, such as with a
  certificate's wrong path, leaves those before.
- **The address clients use**: shown first in the console and used in the lines for clients, such as the local
  port of an SSH tunnel. `https://`, or `http://` to this computer only (an SSH tunnel's `localhost`): never a token
  in the clear over the network.
- **The minion's CA at `/ca.pem`**: served by the minion to anyone, without a token, to compare with the
  fingerprint shown in the console.
- **Instructions for your agent, set up once**: the agent first checks whether Kelpy's tools are in its session
  already; otherwise it trusts the CA, registers the server for the user with the token read from a
  variable named after the address, such as `KELPY_MINION_TOKEN_LOCALHOST_5539`, which you set and the agent never
  sees (two tunnels, two names and two variables), and asks for a new conversation.
- **Pairing code**: *New pairing code* in the console shows a code valid 10 minutes, once. A client sends it to the
  minion at `/pair` and gets a temporary access of its own, listed with the others and gone when Minion mode stops.
  Five wrong codes void it; every exchange and wrong code is logged, never the code.
- **Full trust**: a switch on a connected client's row, confirmed with a warning (`u` twice in the terminal UI).
  That client's calls run without asking, the actions that always ask included, and even in Read-only; never with
  access None. Its conversation's modes do not change and decide again at once when it is turned off, for the
  calls already queued too. It ends when the client disconnects or Minion mode stops. Each call it let through is
  marked *Ran under Full trust*; turning it on or off is logged.

## 0.7.2 (2026-12-12)

Kelpy follows where each shell of a command goes, so its own writes are no longer taken for changes made by someone
else, and the Minion console copies the instructions an AI agent needs to work with it.

- **Changes of folder in a command, followed per shell**: a subshell, or a command line given to another shell
  (`bash -c`, `cmd /c`, `pwsh -Command`), moves only itself. After `bash -c 'cd sub && echo x > f'`, `f` is the one
  in `sub`; after `cmd /c cd sub`, the next command still runs where the line started. `pushd`/`popd` and
  `Push-Location`/`Pop-Location` go back where they left, in a child shell too, and `cd sub; cd ..; cd sub` goes
  down from where the line started. A change someone else made meanwhile to a file of the same name elsewhere stays
  in the list of changes, and Kelpy's own write is not shown there as someone else's.
- **Minion mode, a lost question**: a ticket given to `await_call` again, after the client lost the question about
  its call, asks it again while the call waits for approval, instead of answering that the result was given
  already. The call still runs once.
- **Minion console, Copy instructions for your agent**: what an AI agent needs to connect to this minion and to work
  with it, to paste into its conversation, with the
  [guide for agents](https://github.com/Ryadel/Kelpy/wiki/Minion-mode-for-agents). The token is never in it.
- **Minion console**: an approval decided meanwhile no longer shows as waiting again for a moment.
- **Traces of a cut answer**: a minion connection ending before its answer is noted in `logs/remote.log`, and a
  panic in `logs/kelpy.log`, never with a token or what the message quotes.
- **`remember`**: its description tells its limits: one line, at most 2 KiB, any characters, a page name of at most
  40.

## 0.7.1 (2026-12-11)

A Minion mode call approved late is no longer lost, and the console shows each call in full, with its date.

- **Approvals given late still count**: a call not finished within 20 seconds, because it waits for approval or
  still runs, answers the client "Not finished yet" with a ticket and goes on here. The client gets its result with
  the new tool `await_call`, and is told so as it connects. Clients that give a call up after a timeout of their
  own, such as Claude Code in VS Code after about 40 seconds, no longer stop it, and the call runs once. A call
  cancelled within the 20 seconds, with Esc in Claude Code, still stops here.
- **A question dismissed on the client no longer denies**: the action still waits here for your decision. Denying
  it on the client still denies it.
- **Details of each call**: in the Web UI console, *Details* shows a call as its conversation does: the full command
  or change, the reason, the exit code and the output, with Approve, Deny or Stop while it waits or runs.
- **Dates in the console**: each call in the Activity shows its date and time, in the Web UI and the terminal UI,
  and each client the date it connected.
- **Web UI console**: Kelpy's mark in the header, which now says "Clients you allow can work on <this computer>
  using Kelpy", and the Activity in a panel with its own scrollbar, instead of a page growing with every call.

## 0.7.0 (2026-12-08)

Kelpy connects to AI through a GitHub Copilot plan too, and Minion mode has a console of its own in the Web UI and
the terminal UI, where its clients and their calls are followed, approved and disconnected.

- **GitHub Copilot plan**: a fifth way to connect Kelpy to AI. Sign in to GitHub.com or GitHub Enterprise with a
  short code, as VS Code's Copilot or with Kelpy's own GitHub app, *Kelpy AI*, which asks for no permission. Kelpy
  lists the plan's models with their price in credits per million tokens, and the credits used this month, in the
  setup and in the provider menu. In the Web UI, the terminal UI and `kelpy provider`.
- **Signed Windows executable**: `kelpy-windows-x86_64.exe` is signed by Ryadel with Azure Artifact Signing.
- **Kelpy's own commands, by evidence only**: a change found after a command Kelpy ran is taken as the command's
  only if the command names what changed where it writes it (the file it writes, moves or removes, the service it
  starts or stops, the package it installs or removes); a file only read, or named as a value, does not count.
  A change the command does not name, made meanwhile by someone else or by the command itself, stays listed as
  changed outside Kelpy, for you to keep or revert.
- **Auto only from this computer**: a Minion mode client approves or denies one action; it can no longer switch its
  conversation to Auto. Only the administrator on the minion changes its modes.
- **`--minion-access` and `--minion-approval`**: the System access (`read-only` or `full`) and Approval mode (`ask`
  or `auto`) a new Minion mode client starts with, Read-only and Ask unless given. With `full` and `auto`, a client
  that can ask its user, such as Claude Code, gets the remaining approvals there: nobody needs to answer on the
  minion. The client is told what it starts with, and the Web UI and the terminal UI show it.
- **Minion mode's console**: while Minion mode is on, the Web UI and the terminal UI show a console of its own, in
  violet, in place of the conversations: how to connect, what new clients start with, the clients with their own
  System access and Approval mode (changed on their row), and every call live with the reason the client gave for
  it. Actions waiting for approval are decided there, shown as in a conversation: the client that asks, what the
  action would do and why. Kelpy's own conversations stay one link (F7 in the terminal UI) away. Turning Minion
  mode on asks what new clients start with. A client's conversation stays its own when renamed.
- **Disconnect a minion's client**: from its row in the console. Its calls under way, waiting or queued stop, and it
  cannot connect again until Minion mode starts again or the token is renewed.
- **Restart as administrator keeps Minion mode as it is**: on or off, with the modes new clients start with and its
  idle close, as they are at the restart, not as Kelpy started.
- **A renewed minion token ends what the old one started**: clients still waiting to be allowed are no longer asked
  about, a decision taken for the old token lets nobody in, and a client sending it is told that the token was
  renewed.
- **Web UI**: an approval notice is no longer lost when the list of conversations arrives late, and after *Keep
  all* or a revert the list of changes made outside Kelpy is read again, keeping one found meanwhile.
- **`--minion-local`** does not turn Minion mode on by itself: its help and the wiki now say so (`--minion
  --minion-local`).

## 0.6.7 (2026-12-06)

Minion mode explains itself to its clients, and serves this computer only with `--minion-local`. The bar of changes
made outside Kelpy is clearer, and Kelpy's own commands no longer show in it.

- **Changed outside Kelpy**: the bar that lists what was changed after Kelpy is clearer. Its buttons say what they
  do: *Keep modified file* (*Keep current state* for a service or a package) and *Revert to Kelpy's version*, and
  *Keep all* keeps every change at once. The lines with `-` are Kelpy's version, those with `+` what is there now.
- **Kelpy's own commands are not changes made outside it**: what a command run by Kelpy changes among the files,
  services and packages it recorded is recorded as left by that command, no longer listed as changed outside Kelpy.
- **`--minion-local`**: Minion mode on this computer only, over plain HTTP and without a certificate, for clients
  that come through an SSH tunnel: no CA to trust, no port to open.
- **Minion mode explains itself**: a client is told, as it connects, which computer this is and the account
  commands run as, how its calls are approved, how to work as Kelpy's own model does, Kelpy's memory index, and what
  was changed outside Kelpy.

## 0.6.6 (2026-12-06)

Minion mode: another Kelpy, or an MCP client such as Claude Code, can use this Kelpy's tools on this computer, with
each client and each action approved by you.

- **Minion mode**: another Kelpy, or an MCP client such as Claude Code or Codex, uses this Kelpy's tools on this
  computer as its model would, with no AI service needed here. Turn it on with `--minion`, from the Web UI menu,
  *Minion mode*, or with F7 in the terminal UI: MCP over HTTPS on port 7439, or the one of `--minion-port`. See the
  [wiki](https://github.com/Ryadel/Kelpy/wiki/Minion-mode).
- **Each client approved**: a client sends the minion's token and waits for your approval like an SSH connection,
  unless it connects from an address of `--minion-allow`. It is named as it introduces itself, such as
  `inspector-cli/2.17.0`. The token stays the same from one start to the next, in `data/minion-token`, until *New
  token* in the Web UI or `n` in the terminal UI's window replaces it. A wrong token is refused with its reason.
- **Calls as in any conversation**: each client's calls show in a conversation of its own, with the same System
  access, Approval mode and rules as any other. An action that asks for approval asks here and, when the client can
  ask you (Claude Code can), there too: the first answer counts. A call the client cancels (Esc in Claude Code)
  stops here too. The client can read Kelpy's memory of this computer, and its notes in it are signed with its name.
- **The minion's certificate**: from a CA of its own, to download and trust once, made for the name or address each
  client connects by; `--minion-name` adds a public address behind NAT. Or yours, with `--minion-cert` and
  `--minion-key`. Turned on from the Web UI or the terminal UI, Minion mode closes after an hour without calls. A
  minion does not open the AI setup by itself.
- **Approvals waiting in another conversation**: an action that waits for approval in a conversation not open now
  shows. In the Web UI, a dot marks it in the list and a notice opens it. In the terminal UI, the last row names it
  (Ctrl+R to open it) and the list marks it with `!`.
- **`--port`** sets the Web UI's port for one start, in place of the one in `config.toml`. Without either, Kelpy
  takes the port of the last start, or one the system chooses.
- **Terminal UI quit shortcut**: press Ctrl+Q to quit. Ctrl+C is left to the terminal for copying.
- **Next message suggestion**: in the Web UI, the suggestion returns when you clear the message box.

## 0.6.5 (2026-12-04)

When an answer fails, Kelpy now says why and keeps it: the AI service's reason is read in full, stays after a
reload and is noted in `logs/provider.log`.

- **Why an answer ended short stays**: next to *Failed*, *Incomplete* or *Declined*, the reason now shows after a
  reload too, in the Web UI and in the terminal UI. An answer cut short by Kelpy stopping says so.
- **The AI service's reason read in full**: when a ChatGPT or OpenAI answer fails, Kelpy reads the reason wherever
  the service puts it, with its code. When the service gives none, the error shows what it sent, no longer only
  "the answer failed".
- **`logs/provider.log`**: each answer that fails, or that the AI service ends early, is noted there with the time,
  the conversation, the model and the reason, so that failures can be traced afterwards.
- **Clearer hint under the message box**: "Press Enter to send, Shift+Enter for a new line."

## 0.6.4 (2026-12-01)

Always approve covers only the reasons you approved, and Kelpy checks it. Waiting messages are no longer lost,
answers are followed without breaks, and a waiting message has *Edit*.

- **Always approve covers only what you approved**: a command that does several things that ask, such as deleting
  files and restarting, runs without asking only when each of them is always approved; otherwise it asks for the
  first one that is not.
- **Always approve checked by Kelpy**: it is refused when the conversation is no longer in Auto with System access
  Full, and it is saved together with its command, or not at all.
- **Messages given back reach their conversation**: a waiting message given back while another conversation is open
  is in its own message box when you open it again, no longer lost. A message the answer already took no longer
  comes back as *Waiting* when Kelpy's reply to sending it arrives late.
- **Answers followed without breaks**: the page no longer drops the stream of an answer after 45 seconds while
  Kelpy is still sending to it, and when it follows an answer again, the messages that answer goes on after show at
  once, not only after a reload.
- **Edit a waiting message**: the button under a message marked *Waiting* is now called *Edit*. It puts the message
  back in the message box to change it; it is not sent until you send it again.
- **Your last message stands apart**: the bar that shows your last message has a line above it and a light
  background, so it no longer looks part of the menu at the top.

## 0.6.3 (2026-11-30)

Repetitive work in Auto no longer asks for every command: a reason to ask can be approved once for the whole
conversation. The Web UI opens faster.

- **Always approve, for this conversation**: in Auto with System access Full, a command that asks for a reason
  (it deletes files, names a file that may hold secrets, and so on) has a third button, *Always approve (for this
  conversation)*: from then on, the commands of that conversation that ask for the same reason run without asking.
  The card of the command approved this way, and of each one that then ran without asking, says so. Other reasons still ask, and the changes that always ask (SSH, firewall, network, boot,
  package removals) never offer it. What a conversation always approves shows under the message box, with *Revoke*.
  In the terminal UI: Alt+Y, and F6 for the list.
- **Shorter reasons to ask**: the notes on the cards say what needs your approval in one line, such as "File
  deletion tasks require explicit approval, even in Auto mode."
- **Keys beside the buttons in the terminal UI**: *Approve (Ctrl+Y)*, *Deny (Ctrl+N)*.
- **The Web UI opens without waiting for the conversations**: on loading, the page no longer stays on
  "Connecting…" while Kelpy reads the list of conversations, which can take a few seconds when Kelpy is busy saving.
  It opens as soon as Kelpy answers, says *Loading the conversations…*, then opens the most recent one. A new
  conversation started meanwhile stays open.
- **Slow database calls in the log**: a database call that takes a second or more is written to
  `logs/storage.log` in the Kelpy home, with how many calls waited behind it. When Kelpy seems to stall, it says
  where.

## 0.6.2 (2026-11-29)

Messages you send while Kelpy works reach it at its next step, answers no longer stop on the page when its
connection drops, and your last message stays in sight.

- **Writing while Kelpy works**: a message sent during an answer no longer fails with "an answer is already being
  written in this conversation". It waits under the answer, marked *Waiting*, and Kelpy reads it at its next step:
  after the results of the actions it is running, or once it answers. The answer ends there and goes on after your
  message, so a correction or an addition changes what Kelpy does next. *Take back* puts a waiting message back in
  the message box; *Stop* puts back every message still waiting. In the terminal UI, Enter sends while Kelpy
  answers too, and the waiting messages show under the answer.
- **Answers followed again when the connection drops**: when the page lost the stream of an answer, it took the
  answer as ended: the text stopped mid-sentence, the message box came back, a sent message was refused and an
  approval asked meanwhile did not show until the page was reloaded. The page now follows the answer again by
  itself, 2 seconds after the stream drops or after 45 seconds without anything from Kelpy, and a stream that
  fails runs the connection check instead of showing "Kelpy cannot be reached" at once. A connection that died
  without closing no longer leaves the page waiting on "Connecting…".
- **Decisions on the action's card**: when Kelpy refuses an *Approve*, *Deny* or *Stop*, the reason shows on the
  card of that action, no longer above the message box, where it stayed until the next message. When the action
  was already decided, as when the page had fallen behind, the card says so, "Already approved." or "Already
  denied.", and the conversation is read again.
- **Your last message in sight**: in the Web UI, once your last message scrolls out of sight, a bar at the top
  shows it, *Your last message*; select it to go back to it. On the right edge, a mark for each of your messages
  shows where it is in the conversation: point at one to read it, select it to go to it. In the full-screen
  terminal UI, the first line of your last message stays at the top of the conversation, marked ↑.
- **Reasoning kept between steps**: with models that reason, the reasoning of the earlier steps of an answer was not
  sent back to the model at its next step. It now is.

Updating from 0.6.1: Kelpy offers the update at its next start, or run `kelpy update`. The shared records are not
upgraded.

## 0.6.1 (2026-11-23)

The sign-in's QR code in white and black on light terminals too.

- **QR code on a light terminal**: the QR code of the ChatGPT sign-in, in the terminal UI's setup (Ctrl+P) and in
  `kelpy provider`, was drawn in the terminal's own colours, so on a light background it came out inverted and some
  phones did not read it. It is now white and black on any terminal.

Updating from 0.6.0: Kelpy offers the update at its next start, or run `kelpy update`. The shared records are not
upgraded.

## 0.6.0 (2026-11-21)

AI set up inside the terminal UI, the suggested next message, side panels you can resize, and Web UI tabs that no
longer wait on "Connecting…".

- **AI set up inside the terminal UI**: Ctrl+P opens the setup of how Kelpy connects to AI, with the questions of the
  Web UI and of `kelpy provider` in the same order: a ChatGPT plan, with the code to approve and its QR code drawn
  in the terminal; a free service or an API key, the key shown as dots and never kept in the message history; a
  local model, with Ollama installed and a model downloaded if needed. It opens by itself when Kelpy has no AI yet,
  and when a ChatGPT sign-in has ended or a key is missing. Over Kelpy's own SSH server, which has no shell for
  `kelpy provider`, the Web UI is no longer needed to sign in or enter a key. Inline, the setup takes the footer and
  writes what each step explains, the QR code included, into the terminal's history.

- **The suggested next message**: when an answer ends, Kelpy asks the model for the message you would likely send
  next and shows it in grey in the empty message box. Tab puts it in the box; sending stays with you. Typing drops
  it. It never suggests deleting, stopping or overwriting something unless the conversation was already heading
  there. It is one more request to the model after each answer: turn it off with *Suggest the next message* in the
  Web UI menu, F5 in the terminal UI, or `[suggestions] enabled = false` in `config.toml`. The setting applies to
  every conversation and interface.
- **Resizable side panels**: in the Web UI, drag the edge of the conversations list or of the Command log to
  resize it. A line shows when the pointer is over the edge; a double click gives back the usual width, and with
  the edge focused the arrow keys move it. Each browser keeps its widths.
- **Many Web UI tabs at once**: the tabs of a browser now share one connection for what happens in Kelpy, so
  duplicating a tab or opening several no longer leaves the new ones on "Connecting…". Previously each tab kept one
  open, and a browser allows six to the same address.
- **The Web UI through Kelpy's SSH server**: a page closed no longer keeps its forwarded connection's place, and
  forwarded connections have their own limit, 16 per SSH session, beside the 8 terminal UIs and SFTP sessions.
  Previously, after a few pages opened and closed through the same tunnel, new connections were refused.
- **Settings changed at once are all kept**: the provider, the memory and the suggestions, changed at the same moment
  from two interfaces, no longer overwrite each other in `config.toml`.

Updating from 0.5.4: Kelpy offers the update at its next start, or run `kelpy update`. The shared records are not
upgraded.

## 0.5.4 (2026-11-17)

Changes to files that may hold secrets, and the lore steps aside for approvals.

- **Files that may hold secrets can be edited**: in `.env`, `wp-config.php` and similar files, Kelpy now replaces a
  text you give it, without the file being shown to the AI. The card shows only that text and its replacement, at
  each line where it occurs. The AI learns only how many times it occurred. Each change of such a file, edited or
  written whole, asks, in Auto too; only creating a new one does not. A check's messages about such a file, such as
  `php -l`'s, are not shown, as they may quote it. In 0.5.2 these files could only be written whole.
- **Files with credentials, whatever their name**: a file whose text gives a password, a secret, a connection
  string or an API key a value, such as an `appsettings.json` or a `web.config`, is changed in the same way, and the
  AI can mark any other file as sensitive.
- **Replace every occurrence**: a file edit can replace a text every time it occurs, and says how many there were.
  A change that would make a file larger than 20 MiB is refused before anything is written.
- **A NUL character is never written**: a file change whose text holds one is refused. Previously it was written,
  and Kelpy then could not read the file back to check it or put the previous version back.
- **Commands that show nothing of a secret are allowed**: Kelpy no longer refuses to check whether a file that may
  hold secrets exists, or to look at its size, date, permissions or encoding, or count the lines with a given key.
  It still never shows such a file's content to the AI, even with your consent: when the content itself is needed,
  it gives you the command to run. In Auto, a command that names such a file asks first, since counts asked one
  after another could spell out a value.
- **The lore steps aside for approvals**: while an action waits for you to approve or deny it, the lore is hidden,
  and it comes back once Kelpy goes on. Closed with its ×, it stays closed until the answer ends.

Updating from 0.5.2 or 0.5.3: Kelpy offers the update at its next start, or run `kelpy update`. The shared records
are not upgraded.

## 0.5.3 (2026-11-16)

Fixes to streamed answers and the height of the lore carousel.

- **Received text appears before the next command**: the Web UI now shows all received text once its typing
  animation catches up. Previously, the last word or a whole bold phrase or inline command could stay hidden
  until the next action arrived. The text was received and saved; reloading the conversation showed it all.
- **The lore fits each passage**: the band above the message box now grows and shrinks with the current passage,
  with a gentle height transition alongside the text's fade. It no longer keeps the height of the tallest passage
  in the answer. The height animation respects reduced-motion preferences.

Updating from 0.5.2: Kelpy offers the update at its next start, or run `kelpy update`. The shared records are not
upgraded.

## 0.5.2 (2026-11-16)

A quieter Web UI while Kelpy thinks, a larger lore catalogue, and fixes to Auto and the shared memory.

- **Auto asks for programs with spaces in their path**: a command run through a quoted path, as in
  `& "C:\Program Files\PowerShell\7\pwsh.exe" -Command "Remove-Item …"` or
  `"C:\Program Files\Git\usr\bin\rm.exe" …`, is now judged by what it runs, and asks when it deletes files, stops
  SSH or restarts the system. In 0.5.1 it ran without asking.
- **The lore has its own place**: while an answer is written, a passage of lore sits above the message box, a new
  one every 12 seconds (it waits while the pointer is on it), and "Thinking…" stays a single line in the
  conversation. Its × hides it until the answer ends; the crossed eye turns it off in that browser, and *Show lore
  while Kelpy thinks* in the menu at the top right turns it back on.
- **The conversation stays in sight**: the Web UI follows the end of an answer as it grows, and stops only when you
  scroll up. In 0.5.1 a tall passage of lore could leave the end hidden behind the message box.
- **1252 entries of lore**, from 1000: classic SCP Foundation articles, levels and entities of the Backrooms,
  creepypasta, urban legends, cryptids, Japanese urban legends and analog horror, each with its source and credit.
- **Shared memory**: a setting changed and changed back within the same second while another Kelpy was checking it
  is no longer noted as an unexpected change.
- **Updates**: when a new version is out, Kelpy says which one is installed: "(installed version: 0.5.1)".

Updating from 0.5.1: Kelpy offers the update at its next start, or run `kelpy update`. The shared records are not
upgraded: a 0.5.1 and a 0.5.2 can share them.

## 0.5.1 (2026-11-14)

Fixes to the commands Auto runs without asking, to the shared memory and to the terminal UI over SSH.

- **Auto asks again for commands run through another program**: a command that deletes files, stops SSH or restarts
  the system now asks even when another program runs it, as in `sudo -u root rm …`, `sudo -H rm …`,
  `xargs -i rm …`, `cmd /c del …`, `powershell -Command "Remove-Item …"`, `bash -c '…'` or `su -c '…'`. In 0.5.0
  they ran without asking.
- **Shared memory**: when several administrators' Kelpys check the server at once, one that finishes later no
  longer notes an unexpected change that is not there, or clears one another Kelpy has just found.
- **Terminal UI over SSH**: a terminal that does not tell in time where its cursor is now gets the terminal UI on the
  whole screen. In 0.5.0 Kelpy stopped with "The cursor position could not be read within a normal duration".

Updating from 0.5.0: Kelpy offers the update at its next start, or run `kelpy update`. With the memory shared, update
every administrator's Kelpy: 0.5.1 upgrades the shared records, and a 0.5.0 that finds them upgraded stops and asks
to be updated.

## 0.5.0 (2026-11-13)

Kelpy can now share its memory of a server among its administrators, see images and screenshots, run commands in
Auto, and restart itself as administrator.

- **Auto runs commands**: with System access Full and Approval mode Auto, the commands Kelpy writes run without
  asking. Those that look like they could lose data, lock you out or stop the system still ask, and their card says
  why: deleting files or databases, formatting disks, restarting, removing packages, code downloaded or decoded,
  changes to the firewall, network, SSH, sudo, logins, accounts or boot. Kelpy recognizes them by the command's
  text, which is no guarantee. With Read-only, and in Ask and Plan, every command still asks.
- **Shared memory**: the administrators of a server can share Kelpy's memory of it, each with their own Kelpy,
  sign-ins and conversations. The first run asks which memory to use: *Private*, only for you, in your home, or
  *Shared*, in `%ProgramData%\Kelpy` (or `/var/lib/kelpy`), which is available to administrators only, for security
  reasons: Kelpy run without their rights shows it greyed and uses the private one. Shared, it holds the memory's
  pages and the records `server.md` is written from; each change and each note says whose Kelpy made it, and Kelpy
  tells you who did what. The **Memory** menu, under the message box, shows which memory is in use and switches
  between *Private* and *Shared*, for every conversation: Kelpy restarts in a few seconds with your conversations
  and sign-ins, as administrator for the shared memory; answers being written are stopped, and notes are not copied
  from one memory to the other. Started without those rights, Kelpy uses your private memory meanwhile and says why;
  on Windows, in a terminal, it offers to start again as administrator, and the menu can keep the private memory
  from then on.
- **Images and screenshots**: a screenshot pasted in the message box (Ctrl+V), or an image attached with the
  paperclip or dropped on it, goes with the message and shows above it. The model sees it, when it can see images,
  and Kelpy reads its text by OCR: with Windows' own text recognition, offline, or with Tesseract on Linux and macOS
  when installed. The text read shows under the image, and stands in for it for a model that cannot see images. The
  conversation keeps the text, not the image, which Kelpy keeps for the model while it runs. The message waits for
  its uploads, and Stop works while its images are read. Several files can be chosen at once.
- **Web UI**: the code to enter on ChatGPT's page, under the QR code, has a Copy button.
- **Terminal UI**: a message sent without a usable AI provider is no longer lost in a conversation that showed
  *Loading…* forever. Kelpy keeps it in the box and says what is missing, such as "No AI provider configured yet:
  choose one in the Web UI or run 'kelpy provider'". A message Kelpy refuses for another reason comes back to the
  box with the reason, and the conversation no longer waits for an answer that never began. An empty conversation
  says so.
- **Terminal UI**: the Web UI's link on the start screen is a real link in Windows Terminal and most terminals,
  opened with Ctrl+click, and a line under it says how to open it. Ctrl+O opens the Web UI in the browser, signed
  in, from any screen and in the classic Command Prompt too; it is not offered over SSH, where the browser would be
  the server's.
- **Terminal UI and Web UI**: Up and Down in the message box bring back the messages already sent in the open
  conversation, as a shell brings back its commands; Down goes forward again to what was being written.
- **Web UI**: the conversation is wider on large screens. While an answer is being thought out, the creature from
  folklore shown meanwhile is easier to read, with its tradition and its source.
- **Web UI**: the first start, without an AI provider, opens on a welcome with Kelpy's logo and what it does,
  beside the choice of how Kelpy connects to AI.
- **Web UI**: the System access and Approval mode menus close as soon as an option is chosen.
- **Restart as administrator**: when an action fails for lack of administrator rights, the Web UI offers to
  restart Kelpy as administrator, under the action and in the System access menu. Windows asks for consent in its
  own prompt; Kelpy restarts at the same address, and the page reloads by itself, still signed in, with the keys,
  sign-ins and secrets as before.
- **Running `kelpy` again**: when Kelpy is already running, it says where (the Web UI's link), since when, its
  process and version, and its home, then offers to open the terminal UI, open the Web UI, stop Kelpy, or leave it
  running. Stopping asks first when an answer is being written. Without a terminal it prints the same facts and
  `kelpy stop`. While Kelpy is starting or being updated, it waits up to half a minute.

Updating from 0.4: Kelpy offers the update at its next start, or run `kelpy update`. The memory stays private;
choose *Shared* in the Memory menu to share it.

## 0.4.1 (2026-11-09)

Fixes to the terminal UI's start screen and the Web UI, and a Windows install command that also runs from the
Command Prompt.

- **Updates**: when GitHub answers the check for the latest release with an error, such as 504, `kelpy update` names
  it.
- **Terminal UI**: on the start screen, the Web UI, the access code, the home, the account and the vault are listed
  with their names in a column, each value going on under itself; what the AI provider still needs is shown whole.
- **Web UI**: every button, menu item and tab shows the pointing hand.
- **Install on Windows**: the command is now `powershell -c "irm https://kelpy.io/install.ps1 | iex"`, which runs from
  the Command Prompt as well as PowerShell.

Updating from 0.4.0: Kelpy offers the update at its next start, or run `kelpy update`.

## 0.4.0 (2026-11-09)

Kelpy now has a terminal UI, remote access over its own SSH server, and files and secrets.

- **Remote access**: `kelpy --ssh [PORT]` also starts Kelpy's own SSH server: keys only, and each connection waits
  until you allow it in the terminal UI or the Web UI (`--allow-key` for unattended use). A connection gets the
  terminal UI, SFTP to the uploaded files and forwarding to the Web UI only, never a command or a shell. Every
  connection is logged in `logs/remote.log`; without another limit Kelpy stops after 1 hour without activity.
- **Windows Server**: with System access Full, Kelpy installs Windows features, such as IIS, with
  `Install-WindowsFeature`, and creates IIS sites: folder, application pool and HTTP binding, checked by a request to
  the site and removed again if a step fails.
- **Terminal UI**: in an interactive terminal, `kelpy` shows the terminal UI in place of the start-up lines: a start
  screen with Kelpy's mark and the recent conversations, the answers as they are written with each action on one line,
  the actions with Ctrl+Y and Ctrl+N to approve or deny, the conversation's modes (Shift+Tab, F2 to F4), and from 120
  columns a side panel with the conversation's state and how much of the model's context it takes (Ctrl+B). Over SSH
  it draws inline: the conversation goes into the terminal's own history and only a footer is redrawn (`--inline`,
  `--fullscreen`). Its colours follow the terminal's background (`--theme dark|light` where the terminal does not
  tell). It stays in step with the Web UI. Closing it stops Kelpy, asking first while an
  answer is being written. `kelpy tui` opens it for a Kelpy already running, which goes on when it is closed.
  `--no-browser` keeps the browser closed. The first run no longer asks which interface to use.
- **Files**: *Files*, in the top bar, uploads files to the server for Kelpy to use (up to 2 GiB each), lists them,
  and downloads and deletes them; the paperclip in the message box, or a file dropped on it, uploads it and writes
  its path in the message. Uploads go to `workspace/files/`, readable by Kelpy's account only.
- **Secrets**: *Secrets*, in the top bar, lists every secret by name and copies its value on request. Secrets you add
  serve every conversation by placeholder, as `{{secret:name}}`; the model is told their names, never their values.
- **Vault**: secrets can be kept across restarts in `data/vault.json`, encrypted with XChaCha20-Poly1305. The vault
  opens with a passphrase (Argon2id) or with an Ed25519 or RSA key of the SSH agent of Kelpy's session, which unlocks
  it when Kelpy starts; it has as many ways to unlock it as you add. The banner shows a `Vault:` line.
- **Unexpected changes** is the new name of what was *Changed outside Kelpy*: the bar above the conversation, and
  its section in the handover report and in the memory page `server.md`.
- **Web UI**: the Approval menu describes Plan and Auto as each works; an action card offers *Switch to Plan* and
  *Switch to Auto* only when they would change the conversation's mode; the notes of a change show its commands as
  code; actions shorter than a tenth of a second read `< 0.1 s`.

## 0.3.0 (2026-11-06)

Kelpy now runs on macOS and on Linux ARM64.

- **Platforms**: new executables for Linux ARM64 (`kelpy-linux-aarch64`, static like the x86-64 one), macOS on
  Apple silicon (`kelpy-macos-aarch64`) and macOS on Intel (`kelpy-macos-x86_64`). The install command
  `curl -fsSL https://kelpy.io/install.sh | sh` works on macOS too. The macOS executables are not signed by Apple:
  download them with `curl`, as a file downloaded with a browser is blocked by Gatekeeper.
- **macOS changes that always ask**: changes to the SSH configuration, the sudo rules and the other files of the
  floor now always ask on macOS too, where `/etc` is a link to `/private/etc`. The packet filter (`/etc/pf.conf`,
  `/etc/pf.anchors`), the application firewall and the network settings in `/Library/Preferences` are added; a
  change to the packet filter rules is checked with `pfctl -nf /etc/pf.conf`.
- **Updates**:
  - The signature now covers the version: a release lists `VERSION` in `SHA256SUMS`, and Kelpy refuses an
    update whose `VERSION` is not the version it asked for.
  - While an update replaces the executable, Kelpy cannot start in the same home, and `kelpy cleanup` waits.
  - The new executable is prepared in the home's `data` folder; no other file next to the executable is
    created, overwritten or deleted.
  - On Windows, if the new executable cannot be put in place, the old one stays.
  - Downloading and checking an update must end within 15 minutes.
- **`kelpy cleanup`** keeps any runtime or update from starting until it has finished, and deletes a file outside
  Kelpy's folders only if it is a Kelpy executable.
- **Releases**: once published, each release is installed with the install command, and updated to from the
  previous release, on clean Ubuntu, macOS and Windows Server machines.

Updating from 0.2.0: Kelpy offers the update at its next start, or run `kelpy update`.

## 0.2.0 (2026-11-05)

Kelpy checks for new versions and installs them, and releases are signed.

- At start Kelpy checks for a new release, for at most 3 seconds, and asks whether to install it. The new version
  then starts in its place. A declined version is not offered again.
- `kelpy update` installs the latest release on request; `--yes` installs without asking.
- To turn the check off, set `check = false` in the `[updates]` section of `config.toml`.
- `SHA256SUMS` is signed (`SHA256SUMS.sig`). Kelpy installs an update only with a valid signature and a matching
  checksum. To check a release by hand, see the
  [wiki](https://github.com/Ryadel/Kelpy/wiki/Installation-and-first-run#download-by-hand).

Updating from 0.1.0: run the install command again.

## 0.1.0 (2026-11-05)

The first release: one executable for Linux x86-64 and Windows x86-64.

- **Install**: `curl -fsSL https://kelpy.io/install.sh | sh` on Linux, `irm https://kelpy.io/install.ps1 | iex` in
  PowerShell, or download the file for your platform and run it. The first run creates the Kelpy home and can add
  Kelpy to the PATH.
- **AI services**: chat in the Web UI with OpenAI, ChatGPT (sign-in with your plan), Anthropic, any
  OpenAI-compatible service, or local models through Ollama.
- **System access** (None, Read-only, Full) and **approval mode** (Ask, Plan, Auto), with every command in the
  Command log.
- **Changes** to files, services, apt packages and databases shown as a diff, backed up, checked, and restorable.
- **Memory**: a memory of the server, the changes made outside Kelpy, and a handover report.
