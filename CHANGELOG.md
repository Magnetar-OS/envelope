# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [1.7.7] - 2026-12-26

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `ea55b48`).
- Built with Rust 1.101.0, now the minimum supported version (was 1.100.1).
- Built on zbus 6.9, cosmic-pim 8.0.2, cosmic-ext-nib 1.2.5 and cosmic-ext-
  widgets 1.3.5.

## [1.7.6] - 2026-12-22

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `19129b6`).
- Built on cosmic-pim 8.0.1 and cosmic-ext-widgets 1.3.4.
- The sidebar slides in and out when it is shown or hidden, rather than
  appearing and vanishing at once.

## [1.7.5] - 2026-11-28

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `009fb9d`).
- Built with Rust 1.100.1, now the minimum supported version (was 1.100.0).
- Built on cosmic-pim 7 and Nib 1.2.4.

## [1.7.4] - 2026-11-20

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `be7937d`).
- Built with Rust 1.100.0, now the minimum supported version (was 1.99.1).
- Built on cosmic-pim 6, Nib 1.2.3 and zbus 6.5.

## [1.7.3] - 2026-11-07

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `dd108aa`).
- Built on zbus 6 and cosmic-pim 5, as libcosmic now is. Invitations still
  reach a Slate from before DeliverInvitation2.

## [1.7.2] - 2026-11-01

### Changed

- Built on Nib 1.2.2 and cosmic-pim 4.1.2.

## [1.7.1] - 2026-11-01

### Changed

- Built on cosmic-pim 4.1.1 and cosmic-ext-widgets 1.3.1, and the latest
  releases of its other dependencies: tokio 1.54 and rust-embed 8.13.

## [1.7.0] - 2026-11-01

### Fixed

- A recipient whose name has a comma in it — "Doe, Jane" — stays one
  recipient. Replying to her used to split the field into "Doe" and a
  broken "Jane <…>", and typing `"Doe, Jane" <jane@…>` did the same. Names
  that need it are written quoted, and the field is read around the quotes.

### Changed

- Built on cosmic-pim 4.1.
- The sidebar has one Drafts entry. An IMAP account used to show two —
  this device's drafts above the folders and the server's Drafts folder
  among them — and the server's held a copy of every draft in the first, so
  each one was listed twice. The entry sits where the server's Drafts folder
  is and opens the drafts view, which lists this device's drafts and, under
  "From other devices", the server's drafts that are not on this device.
  Opening one of those brings it here to edit, as opening it from the
  folder did.

## [1.6.2] - 2026-11-01

### Fixed

- The rules' state file is written with an fsync of the file and its
  directory, so a power cut right after a sync can no longer leave it empty
  and make the rules skip a window of mail.
- The folder list's scrollbar sits beside the folders instead of over the
  selected folder's highlight.
- The delete buttons in the rules, accounts and aliases lists have tooltips.

### Changed

- Nib's model and text crates come from one source: cosmic-pim-mail's
  crates.io copies are patched to the same git tag Envelope uses, instead of
  building both.

## [1.6.1] - 2026-11-01

### Fixed

- The New message button in the header bar is drawn whole at Spacious
  interface density; the header used to cut off its top half. It dims with
  the window controls when the window is not focused, and its tooltip is
  also its accessible name.

## [1.6.0] - 2026-11-01

### Changed

- Built on cosmic-pim 4, which reads mail with mail-parser 1.0 and stores it
  with rusqlite 0.41. Well-formed mail reads as before.
- A `multipart/alternative` whose HTML part carries a file name shows its
  plain text, and offers the HTML as an attachment.

### Fixed

- A sender's address hidden behind a header that only looks like `From:`
  — a stray colon or blank in the name — is no longer shown as the sender.
  Envelope shows the `From` that DKIM and DMARC verify.
- A `--boundary` written inside a line of the body no longer cuts the
  message short at that point.
- One kind of malformed multipart message crashed Envelope when opened. It
  opens.
- In damaged mail, the body text is shown as the body rather than offered
  as a nameless attachment.

## [1.5.1] - 2026-11-01

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `95236a9`).

## [1.5.0] - 2026-10-21

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `430f3d4`) with
  Rust 1.99.1.
- Escape pressed in a text field now does what Escape does elsewhere in the
  window — closes the command palette or the folder picker, closes a
  composer window (keeping what was typed), or clears the search. It used to
  only take the focus out of the field, so it took a second press.

### Fixed

- Opening an encrypted message whose X25519 session key was too short
  crashed Envelope. It now says the message could not be decrypted. The fix
  is in rpgp 0.21, through cosmic-pim 3.3.0
  ([GHSA-939f-rrrj-p2pc](https://github.com/advisories/GHSA-939f-rrrj-p2pc)).

## [1.4.0] - 2026-10-13

### Added

- An address whose mail servers nothing can find — a domain of its own with
  no published settings — can be added again: the add form asks for the
  incoming and outgoing servers, signs in to both with the password, and
  saves the account only when both took it. Since the add form started
  trying passwords first, such an address could not be added at all.
- An account GNOME Online Accounts keeps has a Manage in Accounts button
  instead of Remove: it opens the Accounts window, where it is removed.
  Removed here, it was linked again from GNOME Online Accounts. Without the
  Accounts window installed, Envelope says where the account is kept.

- A welcome page before there is an account, with one button that opens the
  desktop's Accounts window on its add page. Without the Accounts window
  installed, it opens Envelope's own account form. Envelope opened on three
  empty panes.
- An account added in another application — the Accounts window, Slate,
  Circle — appears within a couple of seconds, without a restart, and the
  welcome page turns into its inbox. One removed elsewhere goes the same
  way: the window moves to another account, or back to the welcome page. One
  whose server was changed elsewhere is reconnected with the new one.
- An Open button on attachments a desktop application reads: a pass opens in
  Pocket, an invitation in Slate, a contact card in Circle, and a PDF or a
  picture in its viewer. The name has to end like one of those and the
  contents have to be one: a program, a script or an archive is not offered
  the button, and a script or a desktop entry named `invoice.pdf` is refused
  with the reason. Everything else is saved as before. The copy that is
  opened is Envelope's own, removed when Envelope next starts.
- Recipients complete from the address book — Circle's contacts — as they
  are typed in To, Cc and Bcc: from two letters of a name or an address, a
  person with two addresses offered as two, an address already in the field
  not offered again.
- The sender's name in the reader opens them in Circle: their card when they
  have one, a search for the address when they do not. Without Circle
  installed, it says so.

### Fixed

- A POP3 account opens its server settings with its POP3 server filled in,
  and a POP3 provider fills the form with it. The form read the IMAP fields
  whatever the protocol, so an account from a provider whose settings name
  only a POP3 server showed an empty server field, and saving it as shown
  stored no server.
- A message the server refused says so again, with the server's reply, and
  that nothing was delivered: in the composer, in the Outbox and in the
  status line. Since 1.3.0 every stopped send was described as one that
  "may or may not have been delivered". The Outbox now words each case on
  its own: refused (edit it, or try again), cannot be sent as written (edit
  it; no Try again), may have been delivered (check Sent first), sending
  interrupted, still retrying a server it could not reach (with when), and
  stopped after the last of its tries.
- A reply marks the message it answers even when that mailbox was
  renumbered before the reply went, or the message was moved: it is found
  again by its Message-ID. Before, the mark was dropped. Replies already in
  the outbox keep what they answer across the upgrade.
- Adding an account with a password tries the password first, and stores
  the account only if the server took it. A wrong password used to be
  stored and fail later as a sync error, and an address whose servers could
  not be found was stored with none. The form now says why the account was
  not added and keeps what was typed. An account added this way also
  carries its provider, so Slate and Circle find its calendars and contacts.
- Signing in with the browser adds the account for whoever actually signed
  in, as the provider reports it, and says so when that is not the address
  typed. Choosing another account in the provider's chooser used to store
  an account named after one address holding the sign-in of another.
- A message whose HTML takes more than two seconds to read — deeply nested
  markup takes the parser time that grows with the square of the depth —
  opens with its text and a note that its formatting was left out, instead
  of keeping the reader waiting. An HTML part that cannot be read at all is
  shown the same way.
- A folder holding a message whose HTML names a character set without a
  value (`<meta http-equiv="Content-Type" content="text/html; charset">`)
  lists again, and the message opens; both failed with an internal error.
  A message with deeply nested markup (some ten thousand elements) no longer
  aborts Envelope when its folder is listed or it is opened. Both are fixed
  in cosmic-pim 3.1.0.

### Changed

- Built against cosmic-pim 3.1.0 and libcosmic `a6ac45c`. Queued mail now
  leaves oldest first. Yahoo, AOL, Proton, mailbox.org, Posteo and GMX
  addresses are recognised when an account is added. A sync that fetched
  mail but could not send the outbox now says so, as a failure, instead of
  only logging it.

## [1.3.1] - 2026-10-03

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `5a8bd94`).

## [1.3.0] - 2026-09-30

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `6af8b70`).
- Built against cosmic-pim 2.1: a message queued on a POP3 account (Send
  later, the undo grace, a send that failed) now goes out; a draft
  addressed to `"Smith, John"` stays one recipient on the server's copy;
  and a sign-in abandoned in the browser gives up after five minutes
  instead of waiting for good.
- Built against cosmic-pim 2.2: a POP3 account whose mail server is down
  still reports what it sent, with the inbox listed as failing, instead of
  the whole check failing.

### Fixed

- With the undo delay set to 0, a message goes out the way the account's
  outbox sends it: through the Gmail or Microsoft Graph API for those
  accounts, and with the Sent copy filed over JMAP for a JMAP account. It
  used to go over SMTP for every account and be filed with IMAP. A message
  the server refuses comes back to the composer with the server's reason
  and the advice to check Sent before sending it again.
- What a POP3 account sends is kept: POP3 servers have no Sent folder, so
  the copy is filed, read, in a Sent folder on this machine, listed with the
  inbox. A sent message used to be kept nowhere.
- An mbox import keeps which messages were read, answered and flagged, as
  mutt and Thunderbird recorded them in the archive. Every imported message
  used to arrive read.
- "Open in calendar" tells Slate who the message was from, so Slate can
  refuse an invitation or a cancellation that was not mailed by the
  meeting's organizer.
- The reply to an invitation goes out from the address the invitation was
  sent to — an alias, when it reached one — instead of always from the
  account's primary address.

## [1.2.0] - 2026-09-29

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `03d7dcb`).
- Built against cosmic-ext-nib 1.2.0: links in the reader open on click, only safe link schemes survive from HTML mail, and deeply nested messages can no longer abort the app.
- Built against cosmic-pim 2: a flag change or move made while a sync is
  running is no longer lost, a sent copy from the outbox is filed in the
  server's own Sent folder, an undo during the send can no longer claim to
  have taken back a message that goes anyway, and two draft saves close
  together leave one copy on the server.
- The applications menu lists the app as Envelope, not "Mail", and files it
  under Office next to Slate and Circle. It was under Network, which COSMIC's
  app library has no folder for.

### Fixed

- A `mailto:` link opened from a browser reaches Envelope. The desktop entry
  declared D-Bus activation, which launchers that honour it answer by calling
  an interface Envelope does not export, so the click did nothing. It also
  stopped claiming `.eml` files, which it would open a window for and then
  ignore.
- A `mailto:` link with a stray `%` in front of an accented letter no longer
  crashes the app, and `Mailto:` in any capitalisation opens a composer.
- Snoozing a conversation leaves behind any message that carries no
  `Message-ID`, instead of putting it away where nothing would bring it back.
- Snoozing is refused on accounts that are not IMAP. Waking needs an IMAP
  session, so on POP3, JMAP, Gmail and Graph accounts snoozed mail left the
  inbox and never came back.
- Filter rules keep running on new mail after the server renumbers the
  inbox, and do not run over the whole inbox when the new numbers happen to
  be higher.
- Quitting with several new, unsaved messages open keeps all of them as
  drafts. Drafts saved within the same millisecond used to replace each other.
- The open folder stays open when a sync brings a longer folder list. The
  selection used to move to whichever folder took its place in the list —
  typically on the first sync after launch — and Rename and Delete acted on
  that folder.
- A bounce noticed after a sync is announced as a notification, like every
  other message. It was written only to the Accounts page's status line.
- A reply, a draft or a message open in a window of its own stays with the
  account it was opened from. After switching accounts in the sidebar, Send,
  Save draft, Archive, Delete and the flags in such a window acted through the
  newly selected account: a reply went out over that account's server, and
  Archive filed whichever of its messages happened to share the number.
- Queued messages go out when they are due in every account, not only in the
  one on screen. A send waiting out the undo delay, a Send later, or a reply to
  an invitation stayed queued until its account was selected again.
- A reply sent with the undo delay or with Send later marks the message it
  answers once it goes, as an immediate send does. Taking such a send back
  reopens it as the reply it was.
- Two draft saves close together no longer leave a duplicate copy in the
  server's Drafts folder.
- A reply to an invitation, sent from the calendar, goes out straight away
  instead of at the next check.
- A stored password can be changed on the account's server page. The only
  remedy used to be removing the account and adding it again, which lost its
  rules, queued sends, snoozes and drafts.
- Discarding a queued message asks first, and a queued message can be taken
  back into a composer with Edit. Rows waiting for Send later say when they
  go.
- Deleting a draft asks first.
- Removing an account says how many of its queued messages will then never be
  sent.
- Opening a server draft whose local copy cannot be read says so, instead of
  making a second local copy beside it.
- A filter rule needs an action before it can be added; one without matched
  mail and did nothing.
- A message the server refuses for good — a recipient it will not take,
  credentials it rejects — stays in the composer with the server's reason,
  and is not queued to be refused again on every retry.
- An outbox row being sent right now says so and offers no Edit or Discard,
  and undo at that moment says the message is being sent rather than that it
  already went.

## [1.1.0] - 2026-09-22

### Changed

- Rebuilt against the current COSMIC libraries (libcosmic `03c8f93`).

### Fixed

- Send later opens over the composer it was pressed in. It used to open in the
  main window, behind the composer, and choosing a time there scheduled
  nothing.

## [1.0.1] - 2026-09-16

### Added

- An HTML message shows the sender's styling: colour, background, bold and
  italic, text size and alignment, read from `style=` and from the `bgcolor`
  and `<font>` attributes mail generators still emit. A receipt looks like a
  receipt.

  **A colour cannot hide text.** Every colour is checked against the pixels it
  will actually land on and swapped for your own when it would fall below
  readable contrast — so white-on-white, and the near-misses either side of it,
  cannot be shown at all. Not a filter that might miss one: the check is on the
  result, after transparency is resolved, so there is no way to phrase a colour
  that gets past it. Anything that would fetch, position, or hide is refused
  before it reaches the message at all.

- An HTML message shows its structure. Headings, lists, tables, links and the
  quoted blockquotes a thread is actually made of, instead of the flattened
  text they were being reduced to. Plain-text messages are unchanged — their
  quoted history still folds, which is what the `>` markers are for.

  Nothing new can be fetched. The message is read into a document whose schema
  is the allow-list: a `<script>`, a `<style>` and an inline `style=` have
  nowhere to land, and an image draws its alt text because there is no image
  loader anywhere in the path. A tracking pixel could not fire before and
  still cannot.

### Changed

- The display-security position is now written as the properties it always
  stood for — nothing loads, nothing scripts or styles, one parser — rather
  than as "text only". `04-envelope.md`, `PARITY.md` and `ROADMAP.md` say what
  actually shipped, including what did not: there is no CSS, so a visually
  designed message reads as its structure, and inline CID images remain alt
  text.

- The composer's body is a document rather than a string, on the Nib text
  engine. What you notice: a reply opens with the cursor already in it
  instead of nowhere, Enter inside quoted text keeps the reply quoted
  because the cursor is genuinely inside the quote, and a sent message is
  wrapped from that structure — so a wrapped quoted line keeps its markers
  instead of being re-read out of the finished text to guess where they went.

- Undo steps back over a run of typing rather than a word. A pause starts a
  new step, as does typing somewhere else; the floor is unchanged, so Ctrl+Z
  in a reply still cannot eat the quoted message you never typed.

- Two paragraphs inside a quote go out with a bare `>` between them, and a
  reply written under a quote is separated from it by a blank line. Both are
  what the structure means in `text/plain`, and both are what the next
  client needs in order to re-quote the thread without collapsing it.

- A plain-text message is no longer run through the HTML parser on its way to
  the screen. The parser it came from invents an HTML version of any message
  that has none, and that invention was being taken at face value.

### Fixed

- What the app says, you now see. Every confirmation and warning — sent,
  queued, snoozed mail returning, a rule filing something, a delivery
  failure, a key imported, last session's crash — was written to a status
  line that only the Accounts page rendered. They surface as toasts now,
  over whatever is on screen; the Accounts page keeps its inline line for
  sync progress.

- The composer writes real messages. Its body was a single-line field, so
  Enter did nothing, a pasted quote arrived stripped of its line breaks, and
  every reply opened with the text it was answering flattened into one line.
  It is a proper editor now, which also brings selection, word-by-word
  movement, Home and End, and a right-click menu.

- Removing an account or deleting a filter rule asks first. Both went
  through on a single misclick, with nothing to undo them — while deleting a
  folder had asked all along.
- Single-letter shortcuts keep working. Using the command palette once left
  every one of them dead for the rest of the session, with nothing on screen
  to say why.
- A held modifier no longer fires a bare shortcut: Ctrl+C was reaching the
  composer, Ctrl+V the folder picker, and Ctrl+S the star.
- The folder list scrolls. An account with more folders than fit the window
  had the rest simply unreachable.
- Message text can be selected and copied.
- `Ctrl+Z` in the composer undoes typing rather than the last mail
  operation. It was reaching past the composer entirely and un-archiving a
  conversation the user had finished with — two windows away from what they
  were looking at.
- Outgoing message bodies are wrapped at 72 columns. A paragraph typed into
  the editor went out as one line however long it was, which renders badly
  in clients that do not soft-wrap and worse once quoted into a reply. URLs
  and the signature separator are left intact, and saved drafts keep what
  was typed — the wrap happens on the way out, not on every save.
- List rows keep a fixed height: a long subject or a crowd of recipients is
  clipped with an ellipsis instead of wrapping onto a second line and making
  the list jump as it scrolls.

### Added

- The columns are yours to size: drag the edge beside the sidebar or the
  message list, and both widths are remembered. The edge stays a hairline —
  only the pointer changes over it.
- The composer is one surface rather than a stack of boxes. From, To and the
  subject sit on a shared left edge under muted labels, separated by
  hairlines, with the body running on from them borderless and inset to the
  same edge. Cc and Bcc stay out of the way behind a Cc/Bcc button until
  they are wanted, and appear on their own whenever a draft already carries
  either — a reply-all, or a draft reopened.
- Rows react to the pointer. Every list in the application — folders,
  messages, drafts, the outbox, search results, the palette — now uses the
  desktop's own list-row styling, so hovering highlights and the selection
  is marked with the accent instead of being filled with it.

- Mail is written and read in windows of its own. Composing, replying and
  forwarding open a window per message, the way every desktop mail client
  does it, so a reply sits beside the thread it answers instead of
  replacing it — and two replies can be open at once, which was not
  expressible before. A message can be sent to its own window from the
  reader ("Open in new window", `o`), which leaves the list free to move on
  without taking the message with it. Each window carries the subject as
  its title, files and flags the message it is actually showing, and keeps
  what was typed when it is closed — by its own button, by the compositor,
  or by the application quitting with it open.

- Quoted history folds. A plain-text body is now read as the structure it
  actually has — what this sender wrote, what they were quoting, and their
  signature — with quoted runs collapsed behind a control that says how many
  lines they hold, and shown dimmed when opened. On the fifth reply of a
  thread the two lines that are new are no longer buried under forty that
  are not.

- The composer continues what a line was. Enter inside `> ` quoted text
  keeps the reply quoted, which is what stops the rest of a paragraph being
  attributed to whoever was being quoted; bullets and numbered items
  continue and renumber the same way, and pressing Enter on an empty one
  leaves the list.

- Undo and redo in the composer, by word rather than by keystroke, with the
  cursor returned to where the edit started. `Ctrl+Z` and `Ctrl+Shift+Z`;
  undo stops at the body the composer opened with, so a reply's quoted text
  cannot be undone away.

- The sidebar can be hidden: the header's toggle, `F9`, the menu, and the
  palette all flip it, over the desktop's own show/hide state — so in a
  narrow window it overlays the list, as in the other COSMIC apps.
- OpenPGP, the read half: signed mail is verified against the stored bytes —
  the verbatim original, the only thing a signature can be checked against —
  with honest states: a broken signature is loud, a signer this device holds
  no key for is a quiet note, a good signature bound to a different address
  says exactly that, and a verified one says nothing at all. Encrypted mail
  is declared as encrypted (decryption comes later). Keys arrive the way
  they are actually sent: an `application/pgp-keys` attachment grows an
  Import key button, binding the key to the sender's address in a
  plain-files keyring (`.keys/<address>.asc`) beside the account's mail.

- Labels: `l` opens a picker that applies, clears, filters, and creates
  labels on a conversation; chips show in the list and the reader, and
  `label:` (also `tag:`, `keyword:`) narrows search. Stored as IMAP custom
  keywords through Dovecot's `dovecot-keywords` mapping — the same letters
  and mapping file `mbsync`, `notmuch`, and Dovecot itself read — so labels
  set here appear in other clients and vice versa. Undoable, offline-safe,
  synced by name to the server.

- Accounts are added in Envelope itself: Accounts → Add account takes a
  name, an address, and a password, and finds the servers from the address —
  provider registry, built-in table, autoconfig, probe — so IMAP, JMAP, and
  POP3 accounts are one form. Addresses at a provider whose browser sign-in
  is configured get the sign-in button instead of a password field. When no
  server can be found the account is saved anyway and the server form opens
  on it with the reason. Accounts can be removed from the same page; the
  mail already on disk stays.
- Calendar invitations hand off to the calendar: a message carrying a
  `text/calendar` part with a METHOD grows an "Open in calendar" button that
  hands the invitation, byte-for-byte, to Slate when it is running — the
  accept/decline decision happens there. In return, Envelope accepts
  scheduling replies from Slate and sends them through the durable outbox.
  Neither app launches the other; without Slate, the .ics saves like any
  attachment.
- Bounces read as reports, not correspondence: a delivery failure arriving in
  the inbox is announced in the status line, and opening one shows who could
  not be reached and the server's reason — with the classification that
  matters (a DMARC or quota failure is your provider's problem, not a dead
  address; a full mailbox is not a gone correspondent).
- Send-as aliases: add the other addresses your provider accepts on the
  Accounts page, and the composer grows a From picker. A reply goes out as
  the address the original was sent to, drafts keep the identity they were
  written as, and a missing alias name borrows the account's.
- Undo send: a sent message waits a configurable grace (10 seconds by
  default, in Settings) in the outbox, where `z` takes it back into the
  composer. Send later queues it for later today, tomorrow morning, or next
  week through the same outbox.
- Snooze: `b` (or the menu) puts a conversation away until later today,
  tomorrow morning, or next week. Snoozed mail waits in a Snoozed folder on
  the server — visible from every device — and comes back through the same
  check that fetches new mail: to the folder it was deferred from, and
  unread, with the star it had left untouched. A wake that cannot reach the
  server stays due and is tried again rather than being dropped. Undoable,
  like any move.
- Filter rules: match arriving mail on sender, recipients, subject, or
  mailing list, and file, read, star, or delete it — automation of the verbs
  you already have. Edited on the Filter rules page or by hand in the
  account's `.rules.toml`; rules act on mail that arrives after they exist,
  never retroactively on the archive.
- Server-side drafts: a saved draft now appears in the account's Drafts
  folder, edits replace the server copy rather than accumulating beside it,
  and a discard retires it — including discards made offline. Opening a
  message in the Drafts folder resumes it in the composer, drafts written on
  other devices included. IMAP accounts only for now.
- Folder management: create, rename, and delete folders from the menu or the
  command palette, and move a conversation to any folder with `v` — a picker
  in the palette's shape, with undo.
- A crash now leaves a report under the state directory, and the next launch
  says so once in the status line.

[Unreleased]: https://github.com/Magnetar-OS/envelope/compare/v1.7.7...HEAD
[1.7.7]: https://github.com/Magnetar-OS/envelope/compare/v1.7.6...v1.7.7
[1.7.6]: https://github.com/Magnetar-OS/envelope/compare/v1.7.5...v1.7.6
[1.7.5]: https://github.com/Magnetar-OS/envelope/compare/v1.7.4...v1.7.5
[1.7.4]: https://github.com/Magnetar-OS/envelope/compare/v1.7.3...v1.7.4
[1.7.3]: https://github.com/Magnetar-OS/envelope/compare/v1.7.2...v1.7.3
[1.7.2]: https://github.com/Magnetar-OS/envelope/compare/v1.7.1...v1.7.2
[1.7.1]: https://github.com/Magnetar-OS/envelope/compare/v1.7.0...v1.7.1
[1.7.0]: https://github.com/Magnetar-OS/envelope/compare/v1.6.2...v1.7.0
[1.6.2]: https://github.com/Magnetar-OS/envelope/compare/v1.6.1...v1.6.2
[1.6.1]: https://github.com/Magnetar-OS/envelope/compare/v1.6.0...v1.6.1
[1.6.0]: https://github.com/Magnetar-OS/envelope/compare/v1.5.1...v1.6.0
[1.5.1]: https://github.com/Magnetar-OS/envelope/compare/v1.5.0...v1.5.1
[1.5.0]: https://github.com/Magnetar-OS/envelope/compare/v1.4.0...v1.5.0
[1.4.0]: https://github.com/Magnetar-OS/envelope/compare/v1.3.1...v1.4.0
[1.3.1]: https://github.com/Magnetar-OS/envelope/compare/v1.3.0...v1.3.1
[1.3.0]: https://github.com/Magnetar-OS/envelope/compare/v1.2.0...v1.3.0
[1.2.0]: https://github.com/Magnetar-OS/envelope/compare/v1.1.0...v1.2.0
[1.1.0]: https://github.com/Magnetar-OS/envelope/compare/v1.0.1...v1.1.0
[1.0.1]: https://github.com/Magnetar-OS/envelope/releases/tag/v1.0.1
