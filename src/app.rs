// SPDX-License-Identifier: GPL-3.0-only

//! The Envelope application shell.
//!
//! # Where the work happens
//!
//! Not here. Every rule about mail — what a message is, what UIDVALIDITY means,
//! which order a push and a pull go in — lives in `cosmic-pim-mail`, and every
//! blocking call into it runs on a worker thread. This module is the state
//! machine in between: which account, which folder, which conversation, and
//! what to say while something is in flight.
//!
//! That split is the suite's shape, not a preference. Slate and Circle are thin
//! over the same substrate for the same reason: a sync bug is worth fixing
//! once.

use std::collections::HashMap;

use cosmic::app::{Core, Task};
use cosmic::cosmic_config::{self, CosmicConfigEntry};
use cosmic::iced::Length;
use cosmic::iced::Subscription;
use cosmic::iced::window;
use cosmic::widget::{self, about::About, menu};
use cosmic::{Application as _, ApplicationExt as _};
use cosmic::{Apply as _, Element};
use cosmic_ext_widgets::{header_button, reveal, search_field};
use cosmic_pim_accounts::account::ACCOUNTS_FILE_CHECK_INTERVAL;
use cosmic_pim_accounts::{
    Account, AccountStore, FileStamp, MailEndpoint, MailProtocol, Transport,
};
use cosmic_pim_mail::folder::{Folder, SpecialUse};
use cosmic_pim_mail::model::Flags;
use nib_model::history::Options as HistoryOptions;
use nib_model::state::EditorState;

use crate::actions::{self, Action, Resolved};
use crate::config::Config;
use crate::fl;
use crate::mail::{self, Connection, Conversation, Opened, SyncReport};

const APP_ID: &str = "com.magnetaros.Envelope";
/// Where an outgoing `text/plain` body is wrapped.
///
/// RFC 5322 asks for lines under 78 characters; 72 is the convention on top of
/// it, and the headroom is what lets the message survive being quoted twice
/// without the wrap collapsing. Named here rather than taken from
/// `nib_text::Options::default` so that the number a test asserts on and the
/// number the composer passes are the same one.
const WRAP_COLUMNS: usize = 72;
/// Read from the manifest rather than repeated here, so the About page cannot
/// name a repository the package does not come from.
const REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
const APP_ICON: &[u8] =
    include_bytes!("../resources/icons/hicolor/scalable/apps/com.magnetaros.Envelope.svg");

pub struct AppModel {
    core: Core,
    about: About,
    context_page: ContextPage,
    key_binds: HashMap<menu::KeyBind, MenuAction>,

    /// The suite's account store, re-read whenever it is written.
    accounts: Vec<Account>,
    /// The account list's size and modification time when it was last read,
    /// so a change made by another application is noticed.
    accounts_stamp: FileStamp,
    /// Circle's contacts, as recipients to complete. Shared rather than
    /// cloned into each keystroke's work.
    address_book: std::sync::Arc<Vec<cosmic_pim_core::recipients::Known>>,
    /// The program that adds accounts for the whole desktop. A field so a
    /// test can name one that is not there.
    accounts_window: &'static str,
    /// The contacts application. A field for the same reason.
    contacts_app: &'static str,
    selected_account: Option<String>,
    /// Built from the selected account; `None` when it has no mail endpoint.
    connection: Option<Connection>,

    folders: Vec<Folder>,
    selected_folder: Option<usize>,
    unread: HashMap<String, usize>,

    conversations: Vec<Conversation>,
    selected_conversation: Option<usize>,
    opened: Option<Opened>,

    loading_conversations: bool,
    syncing: bool,
    /// How many sync passes this session has run, so the expensive full
    /// reconciliation can happen on some of them and not all.
    cycle: u64,
    status: Option<String>,
    /// Transient confirmations, shown over whatever is on screen.
    toasts: widget::Toasts<Message>,
    /// What was said this turn, drained into toasts by `update`'s wrapper.
    pending_toasts: Vec<String>,
    list_error: Option<String>,
    reader_error: Option<String>,

    mail_form: Option<MailForm>,
    /// Every window but the main one: messages being written, and messages
    /// being read away from the list.
    ///
    /// A mail client writes in windows. The reading pane is where a mailbox is
    /// triaged, and it is the wrong place to answer from — a reply that
    /// replaces the thread it answers hides the thing being answered, and
    /// two replies at once were not expressible at all.
    windows: HashMap<window::Id, Detached>,
    /// The window whose message is being dispatched, for as long as it is.
    ///
    /// Set by [`AppModel::update`] around the dispatch of anything a detached
    /// window said, and by nothing else. It is what lets one `ComposeSend` arm
    /// serve every composer: the arm asks for *the* composer, and this decides
    /// which one that is. `None` means the main window.
    routed: Option<window::Id>,
    /// Which detached windows are maximized.
    ///
    /// Tracked here because `Core` tracks it for the main window only — every
    /// window-state update libcosmic handles is guarded on the main window id
    /// — and a header bar this application draws itself has to know whether to
    /// square its corners.
    maximized: std::collections::HashSet<window::Id>,
    /// The providers a browser sign-in can reach, loaded once — the registry
    /// is files on disk and does not change under a running app.
    sign_in_providers: Vec<crate::mail::SignInProvider>,
    /// The add-account form, while it is open.
    add_form: Option<AddForm>,
    /// A sign-in is in the browser. One at a time: the flow binds a fixed
    /// loopback port, so a second would fail on the bind and confuse the
    /// first.
    signing_in: bool,
    /// The command palette, while it is open: the query, and which row is
    /// selected.
    palette: Option<(String, usize)>,
    /// The folder dialog, while one is open. At most one of this and the
    /// palette: opening either closes the other.
    folder_dialog: Option<FolderDialog>,
    /// The window the folder dialog was opened from, and so the one it is
    /// drawn over. `None` is the main window. Send later is pressed in a
    /// composer, and a dialog drawn in the main window sat behind the
    /// composer that asked for it — where its buttons also arrived unrouted,
    /// with no composer to schedule.
    folder_dialog_window: Option<window::Id>,
    /// The folders the move picker is showing, as indices into `folders`.
    /// Held in the model because `dialog()` hands out borrows.
    move_rows: Vec<usize>,
    /// The column edge being dragged, if one is.
    dragging: Option<Drag>,
    /// Live column widths. Seeded from the configuration and written back to
    /// it when a drag ends, so the file is touched once per adjustment rather
    /// than once per frame of one.
    sidebar_width: f32,
    list_width: f32,
    /// Shown-at-all on a window wide enough to hold the sidebar beside the
    /// mail. The sidebar is drawn in `view`, not libcosmic's nav slot (see
    /// `view`), so these replace libcosmic's own nav-bar flags, with the same
    /// rules: a narrow window starts with it hidden, and opening it there
    /// keeps it open once the window grows again.
    sidebar_shown: bool,
    /// Shown-at-all on a window libcosmic calls condensed.
    sidebar_shown_condensed: bool,
    /// Which of the two applies now; `sync_sidebar` keeps it current.
    sidebar_open: bool,
    /// Each conversation's label chips, parallel to `conversations`.
    conversation_labels: Vec<Vec<String>>,
    /// Every label the open folder knows, for the picker.
    known_labels: Vec<String>,
    /// What the label picker shows: `(name, applied to the selection)`.
    /// Held in the model because `dialog()` hands out borrows.
    label_rows: Vec<(String, bool)>,
    /// The account's filter rules, as loaded for the Rules page.
    rules: Vec<cosmic_pim_mail::rules::Rule>,
    rule_form: RuleForm,
    /// The move dropdown's rows: labels for the view, wire names to store.
    /// Index 0 is "no move". Held in the model because dropdown labels must
    /// outlive the view.
    rule_move_labels: Vec<String>,
    rule_move_wires: Vec<String>,
    /// What can be taken back, newest last. Capped, because each move entry
    /// holds its messages' bytes.
    undo_stack: Vec<UndoEntry>,
    /// The rows the palette is showing, recomputed when the query changes.
    /// Held in the model because `dialog()` hands out borrows, and a view
    /// cannot borrow from a value it computed itself.
    palette_rows: Vec<(Action, String)>,
    /// Local drafts for the selected account, newest first.
    drafts: Vec<cosmic_pim_mail::drafts::Saved>,
    /// Drafts in the server's Drafts folder that this device holds no record
    /// of, listed under the local ones in the one Drafts view.
    foreign_drafts: Vec<mail::ForeignDraft>,
    showing_drafts: bool,
    outbox: Vec<cosmic_pim_mail::outbox::Queued>,
    showing_outbox: bool,
    /// The merged view of every account's inbox.
    unified: Vec<mail::UnifiedConversation>,
    showing_unified: bool,

    /// How many text inputs currently have focus.
    ///
    /// A counter rather than a flag: focus moves *between* inputs, and the
    /// unfocus of the one being left can arrive after the focus of the one
    /// being entered. A flag would flicker to false and let a keystroke meant
    /// for a text field fire a shortcut.
    search_focused: bool,
    /// The first key of a chord, waiting for its second.
    pending_chord: Option<char>,
    /// Settings that persist between runs, and are picked up live when another
    /// process changes them.
    config: Config,
    /// The interval field's text, which is not the setting: a half-typed number
    /// must not be rejected on every keystroke.
    poll_seconds: String,
    /// The undo-send grace field's text, for the same reason.
    send_delay: String,
    /// Which generation of inbox watch is current.
    ///
    /// A watch is a blocking thread parked in IDLE for minutes; it cannot be
    /// cancelled, only outlived. Switching accounts bumps this, the stale
    /// thread's eventual result carries the old number and is dropped, and the
    /// thread itself dies at its next timeout.
    watch_generation: u64,
    /// Whether a watch task is currently parked, so exactly one exists.
    watching: bool,
    /// The session bus connection libcosmic owns for single-instance, once
    /// handed over. What the iMIP hand-off calls Slate on; `None` before the
    /// runtime connects, in which case the hand-off degrades to the save
    /// affordance like any other absence.
    dbus: Option<zbus::Connection>,

    /// What is in the search box. Empty means the box is closed.
    search: String,
    results: Vec<cosmic_pim_mail::Hit>,
    searching: bool,

    /// Which of the open message's quoted runs the reader has been asked to
    /// show, by their index among its blocks.
    ///
    /// Cleared whenever a message is opened: "show this quote" is a decision
    /// about the message being read, and carrying it to the next one would
    /// unfold a run of history nobody asked to see.
    expanded_quotes: std::collections::HashSet<usize>,
}

/// How many search results are shown.
///
/// A cap rather than paging: somebody who gets 500 hits needs a better query,
/// not a second page, and the honest answer to "there are more" is to say so.
const SEARCH_LIMIT: usize = 200;

/// The search box, so a keystroke can put the cursor in it.
static SEARCH_ID: std::sync::LazyLock<cosmic::widget::Id> =
    std::sync::LazyLock::new(|| cosmic::widget::Id::new("search"));

/// What a window other than the main one is showing.
///
/// One enum rather than two maps because the answer to "what is in this
/// window" has to be exhaustive: a window whose contents cannot be named is a
/// window that cannot be drawn, and `view_window` is called for every id the
/// runtime knows about.
pub enum Detached {
    /// A message being written. Boxed, like the message being read: a composer
    /// carries an editor's worth of state, and every window map entry would
    /// otherwise be sized for it.
    Compose(Box<Composer>),
    /// A message being read away from the list.
    Read(Box<Reading>),
}

impl Detached {
    /// The account this window belongs to.
    fn scope(&self) -> &Scope {
        match self {
            Self::Compose(composer) => &composer.scope,
            Self::Read(reading) => &reading.scope,
        }
    }

    fn scope_mut(&mut self) -> &mut Scope {
        match self {
            Self::Compose(composer) => &mut composer.scope,
            Self::Read(reading) => &mut reading.scope,
        }
    }
}

/// The account a window was opened for, and what acting on it needs.
///
/// Carried by the window rather than looked up when a button is pressed. The
/// sidebar can move to another account while a reply is half-written or a
/// message is open in a window of its own, and a window that asked the model
/// "which account" would get the list's answer, not its own: a reply sent over
/// the other account's server, a draft saved into the other account, an
/// Archive that files whichever of the other account's messages happens to
/// share the UID. Kept current when the account it names is edited or synced;
/// see [`AppModel::refresh_scopes`].
#[derive(Clone, Debug)]
pub struct Scope {
    pub connection: Connection,
    /// The account's folders, for the special-use ones — where Sent, Archive
    /// and Trash are. Only a server listing says, so these are the last ones
    /// a sync of this account brought.
    pub folders: Vec<Folder>,
}

/// A server draft opened for editing, in the account it was opened from:
/// its local id and the draft, or why it could not be.
pub type ServerDraft = (Scope, Result<(String, cosmic_pim_mail::Draft), String>);

/// A message put in the outbox by the grace delay or Send later.
#[derive(Clone, Debug)]
pub struct Scheduled {
    /// The account whose outbox holds it — where an undo has to look.
    pub scope: Scope,
    /// The queue id an undo needs.
    pub id: String,
    /// When it goes.
    pub not_before_ms: i64,
    /// The undo grace, rather than a time the user chose.
    pub grace: bool,
}

/// A message open in a window of its own.
///
/// Carries its own folder and conversation rather than reading the main
/// window's selection, and that is the whole point of the type: the list moves
/// on. Archiving from a window opened an hour ago has to file the exchange
/// that window is showing, not whatever happens to be selected now.
pub struct Reading {
    pub scope: Scope,
    pub folder: Folder,
    /// The whole conversation's uids, so filing from here files the exchange
    /// — the same rule the reading pane follows.
    pub uids: Vec<u32>,
    pub opened: Opened,
    /// Which quoted runs this window has been asked to unfold. Per window,
    /// because it is a decision about the message on screen.
    pub expanded_quotes: std::collections::HashSet<usize>,
}

/// What a reader action is acting on.
///
/// Borrowed rather than cloned, and assembled per action rather than stored:
/// the answer to "which message" depends on which window asked, and a stored
/// answer would be the stale one exactly when the two disagree.
struct Target<'a> {
    /// The account the message is in — the window's, or the selected one's.
    connection: &'a Connection,
    /// That account's folders, for the special-use destinations.
    folders: &'a [Folder],
    folder: &'a Folder,
    /// The whole conversation, for the operations that file the exchange.
    uids: &'a [u32],
    /// The one message a flag, a save or an export is about.
    uid: u32,
    /// The message itself, when it is actually open. A conversation can be
    /// selected in the list without one.
    opened: Option<&'a Opened>,
}

/// What a composer's window is called.
///
/// The subject, because that is what the user is writing and what they will
/// look for in a window list. A message with no subject yet is named for what
/// it is, not called "(no subject)" — nobody has failed to write one, they
/// have not written one *yet*.
fn compose_title(subject: &str) -> String {
    let subject = subject.trim();
    if subject.is_empty() {
        fl!("compose")
    } else {
        subject.to_owned()
    }
}

/// What a detached message's window is called.
///
/// Here an empty subject is a fact about the message, and reads as the list
/// reads it.
fn read_title(subject: &str) -> String {
    let subject = subject.trim();
    if subject.is_empty() {
        fl!("no-subject")
    } else {
        subject.to_owned()
    }
}

/// A message being written.
///
/// The addresses are held as **text**, not as parsed mailboxes, and that is on
/// purpose: a half-typed address is not a mailbox, and a composer that reparses
/// on every keystroke either rejects what the user is in the middle of typing or
/// silently drops it. Parsing happens once, on send, where a failure can be
/// explained.
pub struct Composer {
    /// The account this is being written from: whose server sends it, whose
    /// drafts keep it, whose message it answers.
    pub scope: Scope,
    /// The From choices, as dropdown labels — this account's identities, not
    /// the selected account's. Held here because dropdown labels must outlive
    /// the view.
    pub identity_labels: Vec<String>,
    pub draft: cosmic_pim_mail::Draft,
    /// The body being typed, as a document rather than a string.
    ///
    /// A message is prose: it has paragraphs, it is quoted, and it is edited
    /// around rather than only appended to. Holding it as a Nib document is
    /// what makes a quote a `blockquote` node instead of two characters at the
    /// front of a line — so Enter inside one continues it because the caret is
    /// *in* it, not because something re-read the line and copied its prefix.
    ///
    /// The draft keeps the string; it is what gets serialised, mirrored and
    /// sent, and [`Composer::resolved`] is where the two meet.
    pub body: EditorState,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    /// The message being answered, so it can be marked as answered once the
    /// reply is actually away.
    pub answering: Option<cosmic_pim_mail::Answers>,
    /// Set once this has been saved, so re-saving replaces rather than
    /// accumulating a file per edit.
    pub draft_id: Option<String>,
    pub sending: bool,
    /// Whether the Cc and Bcc rows are showing.
    ///
    /// Hidden until asked for. The overwhelming majority of messages go to
    /// one person, and two permanently empty fields in front of every one of
    /// them is furniture between the writer and the writing. Revealed
    /// automatically whenever the draft arrives carrying either — a
    /// reply-all, a reopened draft — because a hidden populated field is a
    /// hidden recipient.
    pub show_cc: bool,
    pub error: Option<String>,
    /// Completions from the address book for the recipient being typed, and
    /// which field it is being typed in.
    pub suggestions: Vec<cosmic_pim_core::recipients::Known>,
    pub suggesting: Option<RecipientField>,
}

/// A recipient field of the composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecipientField {
    To,
    Cc,
    Bcc,
}

impl Composer {
    /// The text of one recipient field.
    fn recipients_mut(&mut self, field: RecipientField) -> &mut String {
        match field {
            RecipientField::To => &mut self.to,
            RecipientField::Cc => &mut self.cc,
            RecipientField::Bcc => &mut self.bcc,
        }
    }

    /// A recipient field was edited: keep the text and complete what is
    /// being typed at its end.
    fn type_recipients(
        &mut self,
        field: RecipientField,
        text: String,
        book: &[cosmic_pim_core::recipients::Known],
    ) {
        self.suggestions = cosmic_pim_core::recipients::complete(book, &text);
        self.suggesting = (!self.suggestions.is_empty()).then_some(field);
        *self.recipients_mut(field) = text;
    }

    /// One of the completions was chosen: writes it into the field it was
    /// offered for, and says which that was.
    fn accept_suggestion(&mut self, index: usize) -> Option<RecipientField> {
        let field = self.suggesting?;
        let known = self.suggestions.get(index)?.clone();
        let text = self.recipients_mut(field);
        *text = cosmic_pim_core::recipients::accept(text, &known);
        self.suggestions.clear();
        self.suggesting = None;
        self.error = None;
        Some(field)
    }

    fn new(
        scope: Scope,
        draft: cosmic_pim_mail::Draft,
        answering: Option<cosmic_pim_mail::Answers>,
    ) -> Self {
        // Read before the draft is moved into the struct below.
        let show_cc = !draft.cc.is_empty() || !draft.bcc.is_empty();
        Self {
            identity_labels: identity_labels(&scope.connection),
            scope,
            to: join(&draft.to),
            cc: join(&draft.cc),
            bcc: join(&draft.bcc),
            // Seeded from the draft, which is how a reply opens with the
            // quoted text it was built with — several lines of it, parsed back
            // into the blockquote it was written as.
            //
            // The history plugin is installed here rather than left to the
            // widget, because it is what makes undo stop at the body the
            // composer opened with: an empty history over the *quoted* document
            // has nothing below it to walk back to, so Ctrl+Z cannot throw away
            // a reply's quoted message the user never typed.
            body: Self::state(&draft.body),
            draft,
            answering,
            draft_id: None,
            show_cc,
            sending: false,
            error: None,
            suggestions: Vec::new(),
            suggesting: None,
        }
    }

    /// Is there anything here worth keeping?
    ///
    /// An empty composer opened and closed again must not leave a file behind
    /// — a Drafts list full of blanks is how the feature stops being useful.
    fn is_worth_saving(&self) -> bool {
        !self.draft.subject.trim().is_empty()
            || !self.body.doc().text_content().trim().is_empty()
            || !self.to.trim().is_empty()
            || !self.cc.trim().is_empty()
            || !self.bcc.trim().is_empty()
    }

    /// A fresh editor state over `body`, with a history.
    ///
    /// `nib_text::parse` is the inverse of what [`Self::text`] writes: quoted
    /// runs come back as blockquotes, blank-line-separated runs as paragraphs,
    /// and the single newlines inside a hard-wrapped paragraph as the hard
    /// breaks they were. A round trip through the two is what lets a draft be
    /// saved as `text/plain` and reopened as a document.
    fn state(body: &str) -> EditorState {
        let schema = nib_model::basic::schema();
        let doc = writing_space(&schema, nib_text::parse(&schema, body), body);
        EditorState::new(schema, doc)
            .with_plugins(vec![nib_model::history::history(HistoryOptions::default())])
    }

    /// Performs one editor action on the body.
    ///
    /// Almost nothing happens here, and that is the change: continuing a quote
    /// on Enter, coalescing a run of typing into one undo step and restoring
    /// the caret where an edit began were all this composer's problem when the
    /// body was a string beside a widget that remembered nothing. They are the
    /// document's problem now — Enter is `split_block` against a schema that
    /// knows the caret is inside a `blockquote`, and undo is a step inverted
    /// against the document it applied to.
    ///
    /// What is left is the two things the *application* has an opinion about:
    /// which transactions to accept, and what a link click means.
    fn edit(&mut self, action: nib::Action) {
        match action {
            nib::Action::Edit(tr) => self.body = self.body.applied(*tr),
            // A link in a composer is text being written, not a destination —
            // but the user pointed at it deliberately, and the same click in
            // the reader opens a browser. Consistency is worth more here than
            // the keystroke it saves.
            nib::Action::Link(href) => {
                if let Err(error) = open::that_detached(&href) {
                    tracing::warn!(%href, %error, "could not open link");
                }
            }
            // The rest are the widget telling the application about itself.
            // Prompt and Mode only ever arrive with modal editing turned on,
            // which a composer does not turn on: a message is written, not
            // navigated.
            nib::Action::Focused
            | nib::Action::Blurred
            | nib::Action::Context { .. }
            | nib::Action::Prompt(_)
            | nib::Action::Mode(_) => {}
        }
    }

    /// Steps the body back one edit. Returns false when there is nothing to
    /// step back to, so the caller can fall through to whatever else Ctrl+Z
    /// might have meant.
    fn undo(&mut self) -> bool {
        let Some(tr) = nib_model::history::undo(&self.body) else {
            return false;
        };
        self.body = self.body.applied(tr);
        true
    }

    fn redo(&mut self) -> bool {
        let Some(tr) = nib_model::history::redo(&self.body) else {
            return false;
        };
        self.body = self.body.applied(tr);
        true
    }

    /// The body as `text/plain`, wrapped or not.
    ///
    /// Wrapping is a property of the *serialiser* rather than a pass over the
    /// result, which is the whole reason the body is a document: a wrapped
    /// quoted line continues with the markers its blockquote implies, because
    /// the prefix is written from the structure rather than copied off the
    /// line above. The string-level wrapper this replaces had to find the
    /// prefix by re-reading what it had just written.
    fn text(&self, wrap: Option<usize>) -> String {
        nib_text::to_text(
            self.body.doc(),
            nib_text::Options {
                wrap,
                // A mail body is prose, not a document with a table of
                // contents: a heading underlined with `===` reads as somebody
                // typing equals signs.
                underline_headings: false,
                ..nib_text::Options::default()
            },
        )
    }

    /// The draft as it should go out: [`Self::resolved`] with the body
    /// wrapped.
    ///
    /// Separate from `resolved` because a *draft* keeps what was typed. Wrapping
    /// on every save would reformat the user's paragraphs under them the next
    /// time they opened it; wrapping once, on the way out, is the only point at
    /// which the line lengths are anyone else's problem.
    fn outgoing(&self) -> cosmic_pim_mail::Draft {
        let mut draft = self.resolved();
        draft.body = self.text(Some(WRAP_COLUMNS));
        draft
    }

    /// The draft with the address fields as currently typed.
    fn resolved(&self) -> cosmic_pim_mail::Draft {
        let mut draft = self.draft.clone();
        draft.to = parse_addresses(&self.to);
        draft.cc = parse_addresses(&self.cc);
        draft.bcc = parse_addresses(&self.bcc);
        // Unwrapped: a *draft* keeps what was typed. Wrapping on every save
        // would reformat the user's paragraphs under them the next time they
        // opened it.
        draft.body = self.text(None);
        draft
    }

    /// Why this cannot be sent yet, if it cannot.
    #[must_use]
    pub fn problem(&self) -> Option<&'static str> {
        self.resolved().problem()
    }
}

/// Puts back the empty paragraph a reply is written in.
///
/// `Draft::reply` spells "here is where you write" as the two newlines its body
/// opens with. A document has no blank lines to carry that — `nib_text::parse`
/// sees nothing before the attribution and starts the document at it — so a
/// reply would open with the caret in front of "On Tuesday, Ada wrote:" and
/// the first keystroke would land inside the attribution line.
///
/// Keyed off the leading newline rather than applied always, because a draft
/// being reopened has already had this done to it: adding a paragraph on every
/// open would grow a blank line at the top of a draft each time it was looked
/// at.
fn writing_space(
    schema: &nib_model::schema::Schema,
    doc: nib_model::node::Node,
    body: &str,
) -> nib_model::node::Node {
    use nib_model::fragment::Fragment;
    use nib_model::mark::Marks;

    if !body.starts_with('\n') {
        return doc;
    }
    let Some(paragraph) = schema.node_id(nib_model::basic::nodes::PARAGRAPH) else {
        return doc;
    };
    let Ok(empty) = schema.create(paragraph, None, Fragment::empty(), Marks::none()) else {
        return doc;
    };
    let mut content = vec![empty];
    content.extend(doc.content().iter().cloned());
    schema
        .create(
            doc.type_id(),
            Some(doc.attrs()),
            Fragment::from_vec(content),
            Marks::none(),
        )
        .unwrap_or(doc)
}

/// An account's From choices, as the composer's dropdown shows them.
fn identity_labels(connection: &Connection) -> Vec<String> {
    connection
        .identities
        .iter()
        .map(|identity| identity.display().to_owned())
        .collect()
}

fn join(mailboxes: &[cosmic_pim_mail::Mailbox]) -> String {
    mailboxes
        .iter()
        .map(|m| cosmic_pim_core::recipients::mailbox(m.name.as_deref().unwrap_or(""), &m.address))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Splits an address field into recipients, accepting `a@b`, `Name <a@b>`
/// and `"Last, First" <a@b>`: a comma inside a quoted name is part of the
/// name, as [`join`] writes it. Addresses are folded to lower case so they
/// match the address book; the substrate validates what comes out.
fn parse_addresses(field: &str) -> Vec<cosmic_pim_mail::Mailbox> {
    use cosmic_pim_core::recipients;
    recipients::split(field)
        .into_iter()
        .map(|entry| {
            let (name, address) = recipients::parse(entry);
            cosmic_pim_mail::Mailbox {
                name,
                address: address.to_ascii_lowercase(),
            }
        })
        .collect()
}

/// The mail-endpoint form, while it is open.
pub struct MailForm {
    pub account_id: String,
    /// Shown as the username field's placeholder: leaving it empty means "the
    /// same login the account already has", which is right far more often than
    /// not.
    pub account_username: String,
    /// Where the account reads and sends its mail.
    pub servers: ServerFields,
    /// Empty means "the login, if it is an address".
    pub from_address: String,
    pub from_name: String,
    /// The additional addresses this account may send as.
    pub aliases: Vec<cosmic_pim_accounts::Alias>,
    /// The alias being typed, as `Name <address>` or a bare address.
    pub alias_input: String,
    /// A new password, when the user typed one. Empty keeps the stored one:
    /// the stored password is never read back into a form.
    pub password: String,
    /// Whether the account signs in with a password at all. A browser
    /// sign-in has none to change; signing in again renews it.
    pub uses_password: bool,
    /// The address discovery works from — usually the From address, which is
    /// the only thing the user reliably knows.
    pub discovering: bool,
    pub discovered_from: Option<String>,
    pub error: Option<String>,
}

impl MailForm {
    fn new(account: &Account) -> Self {
        let mail = account.mail.as_ref();
        Self {
            account_id: account.id.clone(),
            account_username: account.username.clone(),
            servers: ServerFields::of(mail),
            from_address: mail.map(|m| m.from_address.clone()).unwrap_or_default(),
            from_name: mail.map(|m| m.from_name.clone()).unwrap_or_default(),
            aliases: mail.map(|m| m.aliases.clone()).unwrap_or_default(),
            alias_input: String::new(),
            password: String::new(),
            uses_password: account.auth == cosmic_pim_accounts::AuthMethod::Password,
            discovering: false,
            discovered_from: None,
            error: None,
        }
    }

    /// Fills the form in from a provider-registry entry.
    ///
    /// The registry knows more than discovery does — which protocol, and the
    /// JMAP session URL — so a hit here fills everything.
    fn apply_endpoint(&mut self, endpoint: &MailEndpoint) {
        let servers = &mut self.servers;
        let (host, port, transport) = incoming_server(endpoint);
        servers.protocol = endpoint.protocol;
        servers.host = host.to_owned();
        servers.port = port.to_string();
        servers.transport = transport;
        servers.smtp_host = endpoint.smtp_host.clone();
        servers.smtp_port = endpoint.smtp_port.to_string();
        servers.smtp_transport = endpoint.smtp_transport;
        servers.jmap_url = endpoint.jmap_session_url.clone().unwrap_or_default();
        self.discovered_from = Some(fl!("found-provider"));
    }

    /// Fills the form in from what discovery found.
    ///
    /// The From address is left alone: discovery answers "where does this
    /// domain's mail live", and the user may well be sending as an alias.
    fn apply(&mut self, found: &cosmic_pim_mail::Discovered) {
        let servers = &mut self.servers;
        servers.host = found.imap_host.clone();
        servers.port = found.imap_port.to_string();
        servers.transport = mail::transport_of(found.imap_security);
        servers.smtp_host = found.smtp_host.clone();
        servers.smtp_port = found.smtp_port.to_string();
        servers.smtp_transport = mail::transport_of(found.smtp_security);
        servers.username = found.username.clone();
        self.discovered_from = Some(match found.source {
            cosmic_pim_mail::discovery::Source::Known => fl!("found-known"),
            cosmic_pim_mail::discovery::Source::Autoconfig => fl!("found-autoconfig"),
            // Said differently on purpose: a guess that a socket accepted is
            // not the same confidence as a published setting.
            cosmic_pim_mail::discovery::Source::Guessed => fl!("found-guessed"),
        });
    }
}

/// The servers a mail account reads and sends through, as a form holds them:
/// as typed, so a half-typed port is kept rather than refused per keystroke.
///
/// One set of fields for both forms that name servers: the endpoint form,
/// which points an account at them, and the add form's step for an address
/// whose servers nothing could find.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerFields {
    /// Which protocol reads the mail.
    pub protocol: MailProtocol,
    /// The incoming server, whichever protocol that is.
    pub host: String,
    pub port: String,
    pub transport: Transport,
    /// The login, only where it differs from the account's.
    pub username: String,
    /// Empty means "the same host as the incoming one", which is right for
    /// nearly every provider.
    pub smtp_host: String,
    pub smtp_port: String,
    pub smtp_transport: Transport,
    /// The JMAP session resource. Meaningful only when the protocol is JMAP,
    /// and filled in by the provider registry far more often than by hand.
    pub jmap_url: String,
}

/// The incoming server an endpoint names, as host, port and encryption: the
/// POP3 fields for POP3, the IMAP ones otherwise. The form shows one incoming
/// server whichever the protocol, and a provider manifest for a POP3 service
/// fills in only the POP3 fields.
fn incoming_server(mail: &MailEndpoint) -> (&str, u16, Transport) {
    if mail.protocol == MailProtocol::Pop3 {
        (&mail.pop3_host, mail.pop3_port, mail.pop3_transport)
    } else {
        (&mail.imap_host, mail.imap_port, mail.imap_transport)
    }
}

/// One change to [`ServerFields`], as a form field reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEdit {
    Protocol(MailProtocol),
    Host(String),
    Port(String),
    Transport(Transport),
    Username(String),
    JmapUrl(String),
    SmtpHost(String),
    SmtpPort(String),
    SmtpTransport(Transport),
}

impl Default for ServerFields {
    fn default() -> Self {
        Self::of(None)
    }
}

impl ServerFields {
    /// The fields for an endpoint, or the usual defaults for none: IMAP over
    /// TLS on 993, submission over TLS on 465.
    fn of(mail: Option<&MailEndpoint>) -> Self {
        let incoming = mail.map(incoming_server);
        Self {
            protocol: mail.map(|m| m.protocol).unwrap_or_default(),
            host: incoming
                .map(|(host, ..)| host.to_owned())
                .unwrap_or_default(),
            port: incoming.map_or_else(|| "993".to_string(), |(_, port, _)| port.to_string()),
            transport: incoming
                .map(|(.., transport)| transport)
                .unwrap_or_default(),
            username: mail
                .and_then(|m| m.imap_username.clone())
                .unwrap_or_default(),
            smtp_host: mail.map(|m| m.smtp_host.clone()).unwrap_or_default(),
            smtp_port: mail.map_or_else(|| "465".to_string(), |m| m.smtp_port.to_string()),
            smtp_transport: mail.map(|m| m.smtp_transport).unwrap_or_default(),
            jmap_url: mail
                .and_then(|m| m.jmap_session_url.clone())
                .unwrap_or_default(),
        }
    }

    fn edit(&mut self, edit: ServerEdit) {
        match edit {
            ServerEdit::Protocol(protocol) => self.protocol = protocol,
            ServerEdit::Host(host) => self.host = host,
            ServerEdit::Port(port) => self.port = port,
            ServerEdit::Transport(transport) => {
                // The conventional port follows the encryption unless the
                // user has already typed something that is not one of them.
                if self.port == "993" || self.port == "143" {
                    self.port = match transport {
                        Transport::Tls => "993".to_string(),
                        Transport::StartTls | Transport::Plaintext => "143".to_string(),
                    };
                }
                self.transport = transport;
            }
            ServerEdit::Username(username) => self.username = username,
            ServerEdit::JmapUrl(url) => self.jmap_url = url,
            ServerEdit::SmtpHost(host) => self.smtp_host = host,
            ServerEdit::SmtpPort(port) => self.smtp_port = port,
            ServerEdit::SmtpTransport(transport) => {
                if self.smtp_port == "465" || self.smtp_port == "587" {
                    self.smtp_port = match transport {
                        Transport::Tls => "465".to_string(),
                        // 587 is the submission port for STARTTLS. Never 25 —
                        // a client has no business talking to a relay port.
                        Transport::StartTls | Transport::Plaintext => "587".to_string(),
                    };
                }
                self.smtp_transport = transport;
            }
        }
    }

    /// An incoming server and two valid ports: the minimum that could work.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        !self.host.trim().is_empty()
            && self.port.trim().parse::<u16>().is_ok()
            && self.smtp_port.trim().parse::<u16>().is_ok()
    }

    /// The endpoint the fields describe, with no sender: the caller adds the
    /// From address, the name and the aliases where it has them.
    fn endpoint(&self) -> Result<MailEndpoint, String> {
        let Ok(port) = self.port.trim().parse::<u16>() else {
            return Err(fl!("bad-port"));
        };
        let Ok(smtp_port) = self.smtp_port.trim().parse::<u16>() else {
            return Err(fl!("bad-port"));
        };

        // Struct-update over the constructor, so a field the substrate grows
        // — it has already grown five — defaults sensibly here instead of
        // breaking the build or, worse, being zeroed.
        // The one "incoming server" pair the form shows maps to whichever
        // protocol was chosen — a POP3 user typed their POP3 server into it,
        // and asking them which field family that was would be exposing the
        // storage schema as UI.
        let mut endpoint = MailEndpoint {
            protocol: self.protocol,
            imap_port: port,
            imap_transport: self.transport,
            imap_username: Some(self.username.trim().to_owned()).filter(|u| !u.is_empty()),
            smtp_host: self.smtp_host.trim().to_owned(),
            smtp_port,
            smtp_transport: self.smtp_transport,
            jmap_session_url: Some(self.jmap_url.trim().to_owned()).filter(|u| !u.is_empty()),
            ..MailEndpoint::tls(self.host.trim())
        };
        if self.protocol == MailProtocol::Pop3 {
            endpoint.pop3_host = self.host.trim().to_owned();
            endpoint.pop3_port = port;
            endpoint.pop3_transport = self.transport;
        }
        Ok(endpoint)
    }

    #[must_use]
    pub fn transport_index(&self) -> usize {
        transport_index(self.transport)
    }

    #[must_use]
    pub fn smtp_transport_index(&self) -> usize {
        transport_index(self.smtp_transport)
    }

    #[must_use]
    pub fn protocol_index(&self) -> usize {
        crate::ui::accounts::PROTOCOLS
            .iter()
            .position(|p| *p == self.protocol)
            .unwrap_or(0)
    }
}

/// The add-account form: who you are, and the password. The servers are
/// worked out from the address — or, for an address nothing can work them
/// out for, named in a second step.
///
/// Envelope's own front door to the suite's account store. An account added
/// here is the same account Slate and Circle read; what this form has over
/// theirs is that the mail server is looked up rather than asked for.
#[derive(Debug, Clone, Default)]
pub struct AddForm {
    pub name: String,
    pub email: String,
    pub password: String,
    /// What the registry says about the address, refreshed as it is typed.
    pub provider: Option<mail::ProviderNote>,
    /// The servers, once nothing could find them from the address and the
    /// form asks for them instead. `None` until then.
    pub servers: Option<ServerFields>,
    /// Discovery, or a login, is on the network.
    pub adding: bool,
    pub error: Option<String>,
}

impl AddForm {
    /// The address belongs to a provider that signs in with the browser, and
    /// that route is open — so a password field would be asking for a thing
    /// the provider does not issue.
    #[must_use]
    pub fn wants_sign_in(&self) -> bool {
        self.provider
            .as_ref()
            .is_some_and(|p| p.uses_sign_in && p.sign_in_ready)
    }

    /// Whether Add can be pressed: a whole address and a password, and the
    /// servers when the form asks for them.
    #[must_use]
    pub fn can_add(&self) -> bool {
        !self.adding
            && self.email.trim().contains('@')
            && !self.password.is_empty()
            && self.servers.as_ref().is_none_or(ServerFields::is_complete)
    }

    /// The domain of the address typed, which is what the servers belong to.
    #[must_use]
    pub fn domain(&self) -> Option<String> {
        domain_of(&self.email)
    }
}

/// The part of an address after its `@`, as a domain compares.
fn domain_of(email: &str) -> Option<String> {
    email
        .trim()
        .rsplit_once('@')
        .map(|(_, domain)| domain.to_ascii_lowercase())
        .filter(|domain| !domain.is_empty())
}

fn transport_index(transport: Transport) -> usize {
    crate::ui::accounts::TRANSPORTS
        .iter()
        .position(|t| *t == transport)
        .unwrap_or(0)
}

/// One reversible thing the user did.
#[derive(Clone, Debug)]
pub struct UndoEntry {
    /// What the status line says when it is undone.
    pub description: String,
    pub reverse: Reverse,
    /// The account it was done in, which is the one it is undone in. An
    /// entry made from a window of its own can belong to an account the
    /// sidebar has since left.
    pub connection: Connection,
}

/// How an entry is taken back.
#[derive(Clone, Debug)]
pub enum Reverse {
    /// Restore these exact flags, through the same queued path that changed
    /// them.
    Flags {
        folder: Folder,
        previous: Vec<(u32, cosmic_pim_mail::model::Flags)>,
    },
    /// Cancel the queued move and put the held messages back.
    ///
    /// This one has a deadline the stack does not control: once the writeback
    /// queue drains, the move has happened and the reverse honestly fails.
    Unmove {
        folder: Folder,
        messages: Vec<cosmic_pim_mail::store::RemoteMessage>,
    },
    /// Take a scheduled send back out of the outbox and reopen it.
    ///
    /// The other reverse with a deadline: once the message goes, the honest
    /// answer is that it went.
    CancelSend {
        id: String,
        /// The account's folders, for the composer the undo reopens.
        folders: Vec<Folder>,
    },
}

/// How much history is kept.
///
/// Small, because a move entry holds its messages' bytes, and because an undo
/// stack is for the mistake just made — nobody unwinds forty steps of triage,
/// they re-triage.
const UNDO_DEPTH: usize = 10;

/// Which folder dialog is open, and its editable state.
///
/// Rename and delete act on the folder selected in the sidebar; the enum does
/// not carry one so the dialog cannot outlive a folder-list refresh and act
/// on a folder that moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderDialog {
    Create {
        name: String,
    },
    Rename {
        name: String,
    },
    Delete,
    /// The snooze presets.
    Snooze,
    /// The label picker: its query, and which row is highlighted.
    Label {
        query: String,
        selected: usize,
    },
    /// The send-later presets — the same moments, a different verb.
    SendLater,
    /// Removing an account, which forgets its password.
    RemoveAccount {
        id: String,
        name: String,
        /// Messages waiting in its outbox, which will then never be sent.
        queued: usize,
    },
    /// Deleting a filter rule.
    DeleteRule {
        index: usize,
        name: String,
    },
    /// Discarding a message waiting in the outbox — the only copy of it.
    DiscardQueued {
        id: String,
        name: String,
    },
    /// Deleting a draft, here and in the server's Drafts folder.
    DeleteDraft {
        id: String,
        name: String,
    },
    /// The move picker: its query, and which row is highlighted.
    Move {
        query: String,
        selected: usize,
    },
}

/// When snoozed mail comes back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnoozePreset {
    /// Three hours from now.
    LaterToday,
    /// Tomorrow at 08:00, local time.
    Tomorrow,
    /// Next Monday at 08:00, local time.
    NextWeek,
}

impl SnoozePreset {
    /// The return time, computed at the moment of choice — never at view
    /// time, where "later today" would drift as the dialog sat open.
    #[must_use]
    pub fn until_ms(self) -> i64 {
        use chrono::{Datelike as _, Duration, Local, NaiveTime};
        let now = Local::now();
        let at_eight = |date: chrono::NaiveDate| {
            NaiveTime::from_hms_opt(8, 0, 0)
                .map(|time| date.and_time(time))
                .and_then(|naive| naive.and_local_timezone(Local).earliest())
                .map(|moment| moment.timestamp_millis())
        };
        match self {
            Self::LaterToday => (now + Duration::hours(3)).timestamp_millis(),
            Self::Tomorrow => at_eight(now.date_naive() + Duration::days(1))
                .unwrap_or_else(|| (now + Duration::hours(18)).timestamp_millis()),
            Self::NextWeek => {
                let ahead = 7 - i64::from(now.weekday().num_days_from_monday());
                let ahead = if ahead == 0 { 7 } else { ahead };
                at_eight(now.date_naive() + Duration::days(ahead))
                    .unwrap_or_else(|| (now + Duration::days(ahead)).timestamp_millis())
            }
        }
    }
}

/// Which column edge is being dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Split {
    /// Between the folder sidebar and the message list.
    Sidebar,
    /// Between the message list and the message.
    List,
}

/// A column drag in progress.
///
/// The origin width and the cursor's first position are both recorded so the
/// column tracks the pointer exactly, however much padding the shell puts
/// around the panes. Deriving the width from the raw cursor position instead
/// would make the edge jump to the pointer on the first pixel of movement.
#[derive(Clone, Copy, Debug)]
pub struct Drag {
    pub split: Split,
    origin: f32,
    from_x: Option<f32>,
}

#[derive(Clone, Debug)]
pub enum Message {
    LaunchUrl(String),
    /// Nothing to do.
    ///
    /// The reader's editor reports focus, blur and right-clicks as well as the
    /// link activations it is wired up for, and a handler has to return
    /// *something* for each. This is that something — a message the dispatcher
    /// answers with `Task::none()` rather than four variants nothing acts on.
    Ignored,
    ToggleContextPage(ContextPage),

    AccountSelected(String),
    SyncNow,
    /// The periodic check. Distinct from [`Self::SyncNow`] because it must be
    /// silent about doing nothing.
    Poll,
    /// Boxed, like the other loaded-a-lot-of-data variants below: an enum is
    /// sized to its largest variant, and a `LaunchUrl` should not carry a
    /// folder list's worth of padding around with it.
    SyncFinished(Box<Result<SyncReport, String>>),

    FolderSelected(usize),
    ConversationsLoaded(Result<(Vec<Conversation>, Vec<Vec<String>>), String>),
    ConversationSelected(usize),
    MessageOpened(Box<Result<Opened, String>>),

    /// Hand the open message's calendar part to Slate.
    OpenInCalendar,
    /// The hand-off came back — accepted, refused, or no calendar running.
    InvitationDelivered(Result<crate::scheduling::Delivered, String>),

    ToggleRead,
    ToggleFlagged,
    Archive,
    Delete,
    /// A local mutation finished; reload the folder either way, and remember
    /// how to take it back if it said how.
    Mutated(Box<Result<Option<UndoEntry>, String>>),
    /// An undo finished.
    Undone(Result<String, String>),

    MailFormStart(String),
    MailFormServer(ServerEdit),
    MailFormPasswordChanged(String),
    MailFormFromAddressChanged(String),
    MailFormFromNameChanged(String),
    MailFormAliasInputChanged(String),
    MailFormAliasAdded,
    MailFormAliasRemoved(usize),
    MailFormCancel,
    MailFormSave,
    MailFormDiscover,
    AddFormStart,
    AddFormCancel,
    AddFormNameChanged(String),
    AddFormEmailChanged(String),
    AddFormPasswordChanged(String),
    AddFormServer(ServerEdit),
    AddFormConfirm,
    /// The add form's account was stored, or why not.
    AddFormFinished(Box<Result<String, mail::NotAdded>>),
    AccountRemove(String),
    /// Opens the Accounts window for an account GNOME Online Accounts keeps,
    /// which is where it is removed.
    AccountManageElsewhere(String),
    SignInStarted(String),
    SignInFinished(Box<Result<mail::SignedIn, String>>),
    PaletteQueryChanged(String),
    PaletteSubmitted,
    PaletteInvoked(Action),
    MailFormDiscovered(Box<Result<cosmic_pim_mail::Discovered, String>>),

    Compose,
    Reply {
        all: bool,
    },
    Forward,
    /// The composer's From dropdown.
    ComposeFromSelected(usize),
    /// Open the Accounts page — the sidebar's empty state offers it, since
    /// that is the one thing to do about having no folders.
    OpenAccounts,
    /// Open the desktop's Accounts window on its add page, from the welcome
    /// page.
    SetUpAccount,
    /// Time to look whether the shared account list changed on disk.
    AccountsFileCheck,
    /// Show who sent the open message in Circle.
    ShowSender(String),
    /// Write an attachment out and open it in its application.
    OpenAttachment(usize),
    /// Where the attachment to open was written.
    AttachmentStaged(Result<std::path::PathBuf, mail::NotOpened>),
    /// Reveal the Cc and Bcc rows.
    ComposeShowCc,
    ComposeToChanged(String),
    /// One of the address book's completions for a recipient was chosen.
    ComposeSuggestionPicked(usize),
    /// The address book, read off the UI thread.
    AddressBookLoaded(std::sync::Arc<Vec<cosmic_pim_core::recipients::Known>>),
    ComposeCcChanged(String),
    ComposeBccChanged(String),
    ComposeSubjectChanged(String),
    /// One edit in the body: a keystroke, a paste, a selection drag. The
    /// editor owns the text and reports what happened to it.
    ComposeBodyAction(Box<nib::Action>),
    /// Close and keep what was typed.
    ComposeCancel,
    /// Close and throw it away — the explicit choice, not the default.
    ComposeDiscard,
    DraftsLoaded(Vec<cosmic_pim_mail::drafts::Saved>, Vec<mail::ForeignDraft>),
    /// A draft from the server's Drafts folder, by UID, to adopt and edit.
    ForeignDraftOpened(u32),
    ShowDrafts,
    ConfigChanged(Config),
    /// An inbox watch came back. The generation says whether it is still ours.
    WatchEnded {
        generation: u64,
        outcome: Result<crate::mail::WatchOutcome, String>,
    },
    PollSecondsChanged(String),
    MarkReadOnOpenChanged(bool),
    /// One of the registry's actions, however it was invoked.
    Act(Action),
    /// A toast expired or was dismissed.
    ToastClosed(widget::ToastId),
    /// A column edge was grabbed.
    SplitPressed(Split),
    /// The pointer moved while a column edge is held, in window coordinates.
    SplitMoved(f32),
    /// The column edge was let go; the width becomes the remembered one.
    SplitReleased,
    KeyPressed(
        cosmic::iced::keyboard::Modifiers,
        cosmic::iced::keyboard::Key,
        Option<cosmic::iced::keyboard::key::Physical>,
    ),
    /// Show or hide one of the open message's quoted runs.
    ToggleQuote(usize),
    SearchFocused,
    SearchUnfocused,
    ShowOutbox,
    ShowUnified,
    UnifiedLoaded(Vec<mail::UnifiedConversation>),
    /// Open one unified row: switch to its account, then its message.
    UnifiedOpened(usize),
    OutboxLoaded(Vec<cosmic_pim_mail::outbox::Queued>),
    QueuedRetried(String),
    /// Ask before discarding a queued message: it is the only copy.
    QueuedDiscarded(String),
    /// Take a queued message back into a composer.
    QueuedEdited(String),
    SearchChanged(String),
    SearchFinished(Vec<cosmic_pim_mail::Hit>),
    SearchCleared,
    /// Open a search hit, which may be in a folder other than the current one.
    HitOpened(usize),

    SaveAttachment(usize),
    /// Import an `application/pgp-keys` attachment as the sender's key.
    PgpKeyImport(usize),
    PgpKeyImported(Box<Result<String, String>>),
    ExportMessage,
    ImportMbox,
    MboxPicked(Option<std::path::PathBuf>),
    MboxImported(Result<(usize, usize), String>),
    MessageExported(Result<std::path::PathBuf, String>),
    Unsubscribe,
    Unsubscribed(Result<(), String>),
    AttachmentSaved(Result<std::path::PathBuf, String>),
    /// Attach a file the user picked.
    AttachFile,
    FilePicked(Result<Vec<std::path::PathBuf>, String>),
    AttachmentRemoved(usize),
    /// A rule's enabled toggle.
    RuleToggled(usize, bool),
    RuleDeleted(usize),
    RuleFormNameChanged(String),
    RuleFormFieldSelected(usize),
    RuleFormContainsChanged(String),
    RuleFormMarkRead(bool),
    RuleFormStar(bool),
    RuleFormDelete(bool),
    RuleFormMoveSelected(usize),
    RuleFormSubmitted,
    /// A rules pass ran after a sync; `Ok(None)` means nothing to do.
    RulesApplied(Box<Result<Option<mail::RulesReport>, String>>),

    /// A snooze duration was chosen.
    SnoozePicked(SnoozePreset),
    /// The folder's label table arrived for the picker.
    LabelRowsLoaded(Box<Result<Vec<String>, String>>),
    LabelQueryChanged(String),
    /// Apply or clear one label on the selected conversation.
    LabelToggled(String, bool),
    /// The composer's Send later button.
    SendLater,
    /// A send-later moment was chosen.
    SendLaterPicked(SnoozePreset),
    /// A send was queued.
    SendScheduled(Box<Result<Scheduled, String>>),
    /// An undone send came back — or turned out to be gone. Carries the
    /// account it was queued in, which is the one a reopened composer
    /// belongs to.
    SendCancelled(Box<(Scope, Result<mail::Cancelled, String>)>),
    /// Send what is due in every account's outbox.
    DrainDue,
    /// Every account's due sends were attempted.
    OutboxesDrained(Box<mail::Drained>),
    SendDelayChanged(String),
    /// The wake pass finished: how many snoozed messages returned.
    SnoozeWoken(Box<Result<usize, String>>),

    /// One of the folder dialogs was asked for.
    FolderDialogOpened(FolderDialog),
    /// The create/rename dialog's name field changed.
    FolderNameChanged(String),
    /// The move picker's query changed.
    MoveQueryChanged(String),
    /// A folder was picked in the move picker.
    MovePicked(usize),
    FolderDialogConfirmed,
    FolderDialogCancelled,
    /// A folder operation finished on the worker; the string is the status to
    /// show.
    FolderOpFinished(Box<Result<String, String>>),

    DraftOpened(String),
    DraftDeleted(String),
    /// The drafts mirror finished a pass: `Ok(None)` when there was nothing
    /// to do, which is the ordinary case.
    DraftsSwept(Box<Result<Option<cosmic_pim_mail::draft_sync::SweepReport>, String>>),
    /// A message in the Drafts folder came back as something editable.
    ServerDraftOpened(Box<ServerDraft>),
    ComposeSend,
    ComposeSent(Box<crate::mail::Sent>),

    /// Something that happened in a window, to be routed only if that window
    /// is one of ours.
    ///
    /// Keystrokes arrive with the window they were typed in, main window
    /// included; routing the main window's own keys through
    /// [`Self::InWindow`] would make every one of them look detached.
    InWindowIfDetached(window::Id, Box<Message>),
    /// Something a detached window said, and which window said it.
    ///
    /// Every message a detached window's view produces is wrapped in this, and
    /// so is every message the resulting task produces — which is what carries
    /// a send's outcome back to the composer that started it rather than to
    /// whichever window happens to be focused when it lands.
    InWindow(window::Id, Box<Message>),
    /// Move the open message into a window of its own.
    Detach,
    /// A window finished opening.
    WindowOpened(window::Id),
    /// A window was asked to close — by its own header bar, or by the
    /// compositor. Distinct from [`Self::WindowClosed`]: this is the request,
    /// and it is where a draft gets saved.
    WindowCloseRequested(window::Id),
    /// A window is gone, and whatever it held goes with it.
    WindowClosed(window::Id),
    /// The main window is closing, which ends the process and every other
    /// window with it. The last moment anything can be kept.
    WindowsClosing,
    /// A window was resized, which is also the only notice a maximize gives.
    WindowResized(window::Id),
    WindowMaximizedChanged(window::Id, bool),
    /// The header bar of a detached window: drag, and the window buttons.
    WindowDrag,
    WindowToggleMaximize,
    WindowMinimize,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ContextPage {
    #[default]
    About,
    Accounts,
    Settings,
    Shortcuts,
    Rules,
}

/// The add-a-rule form, as typed so far.
///
/// Indices rather than values for the two dropdowns, because a dropdown
/// speaks in rows: `field` indexes [`crate::ui::rules::FIELDS`], `move_to`
/// indexes the labels built beside `rule_move_wires` (0 is "no move").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleForm {
    pub name: String,
    pub field: usize,
    pub contains: String,
    pub mark_read: bool,
    pub star: bool,
    pub delete: bool,
    pub move_to: usize,
}

impl RuleForm {
    /// Is there a rule here: something to match, and something to do?
    ///
    /// A rule with no action matched mail, did nothing to it, and sat in the
    /// list looking like it worked.
    #[must_use]
    pub fn can_add(&self) -> bool {
        !self.contains.trim().is_empty()
            && (self.mark_read || self.star || self.delete || self.move_to > 0)
    }
}

/// The menu's entries are registry actions, so a menu item and the keystroke
/// beside it cannot mean different things.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MenuAction(pub Action);

impl menu::action::MenuAction for MenuAction {
    type Message = Message;

    fn message(&self) -> Self::Message {
        Message::Act(self.0)
    }
}

impl cosmic::Application for AppModel {
    type Executor = cosmic::executor::Default;
    /// What this launch is asking for. See [`crate::flags`] — it is a type
    /// rather than a string because that is what lets a second launch reach
    /// the first over D-Bus instead of opening another window.
    type Flags = crate::flags::Flags;
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, flags: Self::Flags) -> (Self, Task<Self::Message>) {
        let config = cosmic_config::Config::new(Self::APP_ID, Config::VERSION)
            .map(|context| match Config::get_entry(&context) {
                Ok(config) => config,
                Err((why, config)) => {
                    // Reported, not swallowed: a configuration that failed
                    // to load looks exactly like one that was never saved,
                    // and the user would put the setting back and watch it
                    // vanish again.
                    for why in why {
                        tracing::warn!(%why, "could not read the saved settings");
                    }
                    config
                }
            })
            .unwrap_or_default();

        // Last session's opened attachments, before this one can add any.
        mail::clear_opened();
        // Replies Envelope 1.3 queued kept what they answer beside the
        // outbox; it moves onto their records before the first drain sends
        // one without it. Disk only, and nothing to do after the first run.
        mail::retire_answering_sidecars();

        let mut model = Self::with_config(core, config);
        model.accounts_stamp = FileStamp::accounts_file();
        model.accounts = load_accounts();
        model.sign_in_providers = mail::sign_in_providers();
        // A crash last session is said once, here, rather than never: the
        // process is usually started by a desktop entry, so the panic message
        // on stderr went nowhere anyone will look.
        model.status = crate::crash::take_unreported()
            .last()
            .map(|report| fl!("crashed-last-time", path = report.display().to_string()));
        // The crash notice is a toast as well as a status line: the drawer
        // is closed on launch, and a notice nobody can see is not a notice.
        if let Some(text) = model.status.clone() {
            model.pending_toasts.push(text);
        }
        // The account that was open last, if it is still there. Falling back to
        // the first rather than to none: an application that opens on nothing
        // when its remembered account was removed is one the user has to
        // rescue.
        model.selected_account = model
            .accounts
            .iter()
            .find(|account| account.id == model.config.last_account)
            .or_else(|| model.accounts.first())
            .map(|account| account.id.clone());
        model.rebuild_connection();

        // A link the desktop handed us opens straight into a composer window.
        // Done before the folder load so the user sees what they clicked on
        // rather than an inbox that grows a composer a moment later.
        let launched = model.launch(flags.launch.as_ref());

        // The window is filled from disk first and the server is asked
        // afterwards, in that order: the mailbox is already there, so there is
        // no reason for the first frame to wait on a network round trip.
        let cached = model.load_cached_folders();
        let drafts = model.reload_drafts();
        let outbox = model.reload_outbox();
        let first_sync = model.sync_now();
        (
            model,
            Task::batch([
                launched,
                cached,
                drafts,
                outbox,
                first_sync,
                load_address_book(),
            ]),
        )
    }

    fn header_end(&self) -> Vec<Element<'_, Self::Message>> {
        // libcosmic's `search_input` underneath rather than a plain field: it
        // is the desktop's own search control — the magnifier, the Search
        // style, and the insets that go with them — so this reads as the same
        // field the file manager and the settings app have. `search_field`
        // adds a clear button only while there is text to clear.
        let search = search_field(fl!("search"), &self.search, Message::SearchCleared)
            .id(SEARCH_ID.clone())
            .on_input(Message::SearchChanged)
            // Every text field reports focus, so single-letter shortcuts know
            // to stay out of the way.
            .on_focus(Message::SearchFocused)
            .on_unfocus(Message::SearchUnfocused)
            .width(Length::Fixed(260.0));

        vec![search.into()]
    }

    fn header_start(&self) -> Vec<Element<'_, Self::Message>> {
        vec![
            // libcosmic draws its own toggle only for a nav bar of its own,
            // and ours is drawn in `view` (see `nav_model`), so the stock
            // button is placed here by hand and routed through the registry
            // like every other action.
            widget::nav_bar_toggle()
                .active(self.sidebar_open)
                .on_toggle(Message::Act(Action::ToggleSidebar))
                .into(),
            // The one thing a mail client is for that is not reading. It was
            // reachable only from the menu and from `c`, which makes writing
            // a message the one common action with no button — every mail
            // client worth measuring against puts it in the toolbar, first.
            header_button(
                widget::icon::from_name("mail-message-new-symbolic"),
                fl!("compose"),
                Message::Act(Action::Compose),
            )
            .focused(
                self.core
                    .focus_chain()
                    .iter()
                    .any(|id| Some(*id) == self.core.main_window_id()),
            )
            .into(),
            menu::bar(vec![menu::Tree::with_children(
                menu::root(fl!("app-title")).apply(Element::from),
                menu::items(
                    &self.key_binds,
                    vec![
                        item(Action::Compose),
                        item(Action::ImportMbox),
                        menu::Item::Divider,
                        item(Action::Snooze),
                        item(Action::Label),
                        item(Action::Detach),
                        item(Action::MoveToFolder),
                        item(Action::NewFolder),
                        item(Action::RenameFolder),
                        item(Action::DeleteFolder),
                        menu::Item::Divider,
                        item(Action::Search),
                        item(Action::Sync),
                        item(Action::ToggleSidebar),
                        menu::Item::Divider,
                        item(Action::Rules),
                        item(Action::Shortcuts),
                        item(Action::Settings),
                        item(Action::Accounts),
                        item(Action::About),
                    ],
                ),
            )])
            // Item height is left to libcosmic, whose default has been
            // dynamic since fcb3865, so a divider is a divider rather than a
            // full row. The default width of 150 is not one for entries like
            // "Rename folder" beside a shortcut column — the label ellipsized
            // and the accelerator had nowhere to sit.
            .item_width(menu::ItemWidth::Uniform(260))
            .into(),
        ]
    }

    fn nav_model(&self) -> Option<&widget::nav_bar::Model> {
        // Folders are a filter over one view, not a set of pages, and the
        // sidebar also carries the account picker. Both are the wrong shape for
        // the stock single-select model. libcosmic's nav slot is also capped at
        // 280px beside the content, narrower than a sidebar dragged wide. With
        // no model, `nav_bar_enabled` stays false and `nav_bar` empty:
        // libcosmic draws neither a slot nor a header toggle of its own (ours
        // is in `header_start`), and `view` draws the sidebar.
        None
    }

    fn on_window_resize(&mut self, _id: window::Id, _width: f32, _height: f32) {
        // Crossing libcosmic's condensed breakpoint happens without a message
        // of ours; this is where it tells us.
        self.sync_sidebar();
    }

    fn subscription(&self) -> Subscription<Self::Message> {
        Subscription::batch([
            // Unconditional. Gating it on "is an account configured" would mean
            // the timer does not exist yet when one is added, and the first
            // check would wait for a restart.
            cosmic::iced::time::every(self.config.poll_interval()).map(|_| Message::Poll),
            // Accounts are the suite's: one added in the Accounts window, or
            // in Slate or Circle, appears here without a restart.
            cosmic::iced::time::every(ACCOUNTS_FILE_CHECK_INTERVAL)
                .map(|_| Message::AccountsFileCheck),
            // Settings changed by another process — cosmic-settings, a text
            // editor — take effect without a restart.
            self.core()
                .watch_config::<Config>(Self::APP_ID)
                .map(|update| Message::ConfigChanged(update.config)),
            // Every key press, decided in `update` — the decision needs the
            // model (is a text field focused, is a chord half-typed) and a
            // subscription does not have it. Carrying the window it was typed
            // in, because that decides *what* it acts on: `e` in a detached
            // message archives that message, and `e` in a composer is a
            // letter.
            cosmic::iced::event::listen_with(|event, status, id| {
                use cosmic::iced::keyboard::Event;
                match event {
                    cosmic::iced::Event::Keyboard(Event::KeyPressed {
                        key,
                        modifiers,
                        physical_key,
                        ..
                    // A key a widget has already handled — a character going
                    // into a text field, a scroll — is not ours to reinterpret.
                    }) if status == cosmic::iced::event::Status::Ignored => Some(
                        Message::InWindowIfDetached(
                            id,
                            Box::new(Message::KeyPressed(modifiers, key, Some(physical_key))),
                        ),
                    ),
                    _ => None,
                }
            }),
            // The window frame this application draws itself needs the state
            // libcosmic keeps for the main window only: whether each window is
            // maximized, and when one has gone.
            // Only while a column edge is held. `mouse_area` reports movement
            // solely while the pointer is over it, and a fast gesture leaves a
            // seven-pixel strip immediately — so the drag is followed at the
            // window level instead, by a subscription that exists for exactly
            // as long as the drag does.
            if self.dragging.is_some() {
                cosmic::iced::event::listen_with(|event, _, _| {
                    use cosmic::iced::mouse::{Button, Event};
                    match event {
                        cosmic::iced::Event::Mouse(Event::CursorMoved { position }) => {
                            Some(Message::SplitMoved(position.x))
                        }
                        cosmic::iced::Event::Mouse(Event::ButtonReleased(Button::Left)) => {
                            Some(Message::SplitReleased)
                        }
                        _ => None,
                    }
                })
            } else {
                Subscription::none()
            },
            cosmic::iced::event::listen_with(|event, _, id| match event {
                cosmic::iced::Event::Window(window::Event::Resized(_)) => {
                    Some(Message::WindowResized(id))
                }
                cosmic::iced::Event::Window(window::Event::CloseRequested) => {
                    Some(Message::WindowCloseRequested(id))
                }
                cosmic::iced::Event::Window(window::Event::Closed) => {
                    Some(Message::WindowClosed(id))
                }
                _ => None,
            }),
        ])
    }

    /// The application is closing.
    ///
    /// A composer's save-on-close path only runs when that *composer* is
    /// closed; without this, quitting with half-written messages open would
    /// discard them — the exact loss the drafts store exists to prevent. Every
    /// open composer, because the main window closing takes the others with
    /// it. The save is synchronous because a `Task` returned here would race
    /// the exit.
    fn on_app_exit(&mut self) -> Option<Self::Message> {
        self.save_open_drafts();
        None
    }

    /// A window is going away.
    ///
    /// libcosmic reports this once the window is actually gone, so it is a
    /// notice rather than a veto — which is why a composer's window is opened
    /// with `exit_on_close_request` off and routed through
    /// [`Message::WindowCloseRequested`] instead, where there is still
    /// something to save. This is the backstop for the closes that do not come
    /// through there, and the main window's own close, which takes every other
    /// window with it.
    fn on_close_requested(&self, id: window::Id) -> Option<Self::Message> {
        Some(if self.core.main_window_is(id) {
            Message::WindowsClosing
        } else {
            Message::WindowClosed(id)
        })
    }

    /// Escape, routed here by libcosmic's `keyboard_nav`.
    ///
    /// Implemented as a hook rather than as one of our own bindings because the
    /// framework already dispatches it: matching it twice would close a
    /// composer *and* a context drawer on one keystroke.
    fn on_escape(&mut self) -> Task<Self::Message> {
        self.escape()
    }

    /// `Ctrl+F`, likewise routed here rather than matched twice.
    fn on_search(&mut self) -> Task<Self::Message> {
        self.act(Action::Search)
    }

    /// A `mailto:` link, or a desktop-entry action, arriving at an instance
    /// that is already running.
    ///
    /// The desktop entry's `Exec` lines start a second `envelope`, and
    /// libcosmic's single-instance support hands that launch over here rather
    /// than starting a second process. A `mailto:` clicked while Envelope is
    /// open would otherwise do nothing at all — the new process exits, and
    /// the running one is never told.
    fn dbus_activation(
        &mut self,
        message: cosmic::dbus_activation::Message,
    ) -> Task<Self::Message> {
        match message.msg {
            cosmic::dbus_activation::Details::Open { url } => {
                // The first mailto: wins. Several at once is not a thing that
                // happens, and opening four composers because a page had four
                // links would be worse than opening one.
                for url in url {
                    if url.scheme().eq_ignore_ascii_case("mailto") {
                        return self.open_mailto(url.as_str());
                    }
                }
                Task::none()
            }
            cosmic::dbus_activation::Details::ActivateAction { action, .. } => {
                match action.parse::<crate::flags::Launch>() {
                    Ok(launch) => self.launch(Some(&launch)),
                    Err(why) => {
                        tracing::warn!(action, %why, "an activation this build does not understand");
                        Task::none()
                    }
                }
            }
            // Plain activation: the window is being raised, which the runtime
            // has already done.
            cosmic::dbus_activation::Details::Activate => Task::none(),
        }
    }

    /// The runtime's session-bus connection, which owns this app's
    /// single-instance name.
    ///
    /// Two uses, both the iMIP hand-off: outgoing calls to Slate ride it, and
    /// the mailer side of the contract — `SendSchedulingReply`, the method
    /// Slate calls to queue a reply, on `Scheduling2` and `Scheduling1` —
    /// is exported here, on the name the connection already owns. An export
    /// that fails leaves Envelope a mailer without the hand-off, which is
    /// the degraded mode the contract already allows for; it is logged, not
    /// fatal.
    fn dbus_connection(&mut self, conn: zbus::Connection) -> Task<Self::Message> {
        self.dbus = Some(conn.clone());
        cosmic::iced::Task::future(async move {
            let mailer = crate::scheduling::Mailer::live();
            if let Err(why) = crate::scheduling::serve(&conn, mailer).await {
                tracing::warn!(%why, "the scheduling interface could not be exported");
            }
        })
        .discard()
    }

    fn dialog(&self) -> Option<Element<'_, Self::Message>> {
        if self.folder_dialog.is_some() {
            // A dialog opened from a window of our own is drawn there, by
            // `view_window`.
            return match self.folder_dialog_window {
                None => self.folder_dialog_view(),
                Some(_) => None,
            };
        }
        let (query, selected) = self.palette.as_ref()?;
        let palette = crate::ui::palette::Palette {
            query,
            matches: &self.palette_rows,
            selected: *selected,
        };
        Some(palette.view())
    }

    fn context_drawer(&self) -> widget::ContextDrawer<'_, Self::Message> {
        match self.context_page {
            ContextPage::About => widget::context_drawer(
                widget::about(&self.about, |url| Message::LaunchUrl(url.to_string())),
                Message::ToggleContextPage(ContextPage::About),
            ),
            ContextPage::Accounts => widget::context_drawer(
                crate::ui::accounts::view(
                    &self.accounts,
                    self.mail_form.as_ref(),
                    self.add_form.as_ref(),
                    crate::ui::accounts::SignIn {
                        providers: &self.sign_in_providers,
                        in_flight: self.signing_in,
                    },
                    self.syncing,
                    self.status.as_deref(),
                ),
                Message::ToggleContextPage(ContextPage::Accounts),
            )
            .title(fl!("accounts")),
            ContextPage::Settings => widget::context_drawer(
                crate::ui::settings::view(&self.config, &self.poll_seconds, &self.send_delay),
                Message::ToggleContextPage(ContextPage::Settings),
            )
            .title(fl!("settings")),
            ContextPage::Shortcuts => widget::context_drawer(
                crate::ui::shortcuts::view(),
                Message::ToggleContextPage(ContextPage::Shortcuts),
            )
            .title(fl!("shortcuts")),
            ContextPage::Rules => widget::context_drawer(
                crate::ui::rules::Rules {
                    rules: &self.rules,
                    form: &self.rule_form,
                    move_labels: &self.rule_move_labels,
                    folders: &self.folders,
                }
                .view(),
                Message::ToggleContextPage(ContextPage::Rules),
            )
            .title(fl!("rules")),
        }
    }

    fn view(&self) -> Element<'_, Self::Message> {
        // Before there is an account, three empty panes say nothing anyone
        // can act on; the welcome page says what to do.
        if self.accounts.is_empty() {
            return widget::row::with_capacity(2)
                .push(self.sidebar_view())
                .push(widget::toaster(&self.toasts, crate::ui::welcome::view()))
                .into();
        }

        let list = if self.showing_unified {
            crate::ui::list::unified(&self.unified)
        } else if self.is_searching() {
            crate::ui::list::results(&self.results, &self.folders, self.searching, SEARCH_LIMIT)
        } else if self.showing_outbox {
            crate::ui::list::outbox(&self.outbox, chrono::Utc::now().timestamp_millis())
        } else if self.showing_drafts {
            crate::ui::list::drafts(&self.drafts, &self.foreign_drafts)
        } else {
            crate::ui::list::List {
                conversations: &self.conversations,
                labels: &self.conversation_labels,
                selected: self.selected_conversation,
                loading: self.loading_conversations,
                error: self.list_error.as_deref(),
            }
            .view()
        };

        // The reading pane, and only the reading pane. Writing happens in a
        // window of its own — see [`Detached`] — so the thread being answered
        // stays on screen beside the answer instead of being replaced by it.
        let right = crate::ui::reader::Reader {
            opened: self.opened.as_ref(),
            error: self.reader_error.as_deref(),
            can_send: Self::can_send(self.connection.as_ref()),
            expanded_quotes: &self.expanded_quotes,
            detachable: true,
        }
        .view();

        let content = widget::row::with_capacity(3)
            .push(
                widget::container(list)
                    // A set width rather than a proportion: a message list is
                    // read down its left edge, and a column that grows with
                    // the window puts the sender and the date at opposite ends
                    // of a wide screen. Which width is the user's to decide —
                    // their folder names and their screen — so the edge is
                    // draggable and the answer is remembered.
                    .width(Length::Fixed(self.list_width))
                    .height(Length::Fill),
            )
            .push(crate::ui::column_handle(Message::SplitPressed(Split::List)))
            .push(
                widget::container(right)
                    .width(Length::Fill)
                    .height(Length::Fill),
            );

        // The sidebar leads the row here rather than filling libcosmic's nav
        // slot, which caps whatever it holds at 280px on a wide window — less
        // than a sidebar dragged wide, whose resize edge it then cut off.
        // libcosmic still pads the left of this view, as it pads the slot.
        //
        // The standard chrome: confirmations surface over the content,
        // wherever the user is looking.
        widget::row::with_capacity(2)
            .push(self.sidebar_view())
            .push(widget::toaster(&self.toasts, content))
            .into()
    }

    /// A detached window: the frame, and whatever it is holding.
    ///
    /// libcosmic's window template stops at the main window — `view_main` is
    /// applied to that one and `view_window` is handed the bare element for
    /// every other — so the header bar, the background and the corners are
    /// drawn here rather than inherited. Everything the contents say is
    /// wrapped in [`Message::InWindow`], which is what lets one `update` serve
    /// every window without a composer having to know its own window id.
    fn view_window(&self, id: window::Id) -> Element<'_, Self::Message> {
        let Some(detached) = self.windows.get(&id) else {
            // A window the runtime knows about and the model does not, which
            // is what a closing window looks like for a frame. The default
            // implementation of this method panics; a blank frame on the way
            // out is a better answer than a crash.
            return widget::Space::new().into();
        };

        let content: Element<'_, Message> = match detached {
            Detached::Compose(composer) => crate::ui::composer::view(
                composer,
                &composer.identity_labels,
                Self::identity_index(composer),
            ),
            Detached::Read(reading) => crate::ui::reader::Reader {
                opened: Some(&reading.opened),
                error: None,
                can_send: Self::can_send(Some(&reading.scope.connection)),
                expanded_quotes: &reading.expanded_quotes,
                // Already in a window of its own; the button would open a
                // window onto the window the user is looking at.
                detachable: false,
            }
            .view(),
        };

        // Squared off when maximized, like every other COSMIC window. The
        // state is this application's to track: libcosmic keeps `Core`'s copy
        // for the main window only.
        let maximized = self.maximized.contains(&id);

        let window = widget::column::with_capacity(2)
            .push(
                widget::header_bar()
                    .title(self.title(id))
                    .focused(self.core.focused_window() == Some(id))
                    .maximized(maximized)
                    .sharp_corners(maximized)
                    .on_close(Message::WindowCloseRequested(id))
                    .on_drag(Message::WindowDrag)
                    .on_maximize(Message::WindowToggleMaximize)
                    .on_double_click(Message::WindowToggleMaximize)
                    .on_minimize(Message::WindowMinimize),
            )
            .push(
                widget::container(content)
                    .width(Length::Fill)
                    .height(Length::Fill),
            );

        // A dialog this window opened, over this window — the framework draws
        // `dialog()` over the main window only. The popover is there with or
        // without one, as in libcosmic's own template, so the widget tree
        // does not change shape when a dialog comes and goes.
        let mut window = widget::popover(window).modal(true);
        if self.folder_dialog_window == Some(id)
            && let Some(dialog) = self.folder_dialog_view()
        {
            window = window.popup(dialog);
        }

        window
            .apply(widget::container)
            .class(cosmic::theme::Container::WindowBackground)
            .width(Length::Fill)
            .height(Length::Fill)
            .apply(Element::from)
            .map(move |message| Message::InWindow(id, Box::new(message)))
    }

    fn update(&mut self, message: Self::Message) -> Task<Self::Message> {
        let task = self.dispatch(message);
        // Anything said this turn becomes a toast, so a confirmation is
        // seen wherever the user is looking — not only inside the
        // Accounts drawer, which was the one place that rendered the
        // status line.
        let announced = self.flush_toasts();
        Task::batch([task, announced])
    }
}

impl AppModel {
    /// The model before anything is read from disk or the bus: no accounts,
    /// no connection, nothing selected, and `config` as the only input.
    ///
    /// `init` fills in the rest. Kept apart so the state machine can be
    /// driven in tests without touching the user's accounts, keyring or
    /// crash reports.
    fn with_config(core: Core, config: Config) -> Self {
        let about = About::default()
            .name(fl!("app-title"))
            .icon(widget::icon::from_svg_bytes(APP_ICON))
            .version(env!("CARGO_PKG_VERSION"))
            .license(env!("CARGO_PKG_LICENSE"))
            .links([(fl!("repository"), REPOSITORY)]);

        let mut model = Self {
            core,
            about,
            context_page: ContextPage::default(),
            // The map libcosmic reads to draw an accelerator beside a menu
            // entry. Built from the registry rather than written out, so the
            // menu shows the shortcut the keyboard handler actually matches.
            key_binds: actions::combinations()
                .into_iter()
                .map(|(bind, action)| (bind, MenuAction(action)))
                .collect(),
            accounts: Vec::new(),
            accounts_stamp: FileStamp::default(),
            address_book: std::sync::Arc::default(),
            accounts_window: crate::handoff::ACCOUNTS_WINDOW,
            contacts_app: crate::handoff::CONTACTS_APP,
            selected_account: None,
            connection: None,
            folders: Vec::new(),
            selected_folder: None,
            unread: HashMap::new(),
            conversations: Vec::new(),
            selected_conversation: None,
            opened: None,
            loading_conversations: false,
            syncing: false,
            cycle: 0,
            status: None,
            toasts: widget::Toasts::new(Message::ToastClosed),
            pending_toasts: Vec::new(),
            list_error: None,
            reader_error: None,
            mail_form: None,
            windows: HashMap::new(),
            routed: None,
            maximized: std::collections::HashSet::new(),
            sign_in_providers: Vec::new(),
            add_form: None,
            signing_in: false,
            palette: None,
            folder_dialog: None,
            folder_dialog_window: None,
            move_rows: Vec::new(),
            dragging: None,
            sidebar_width: config.sidebar_width(),
            list_width: config.list_width(),
            sidebar_shown: true,
            sidebar_shown_condensed: false,
            sidebar_open: true,
            conversation_labels: Vec::new(),
            known_labels: Vec::new(),
            label_rows: Vec::new(),
            rules: Vec::new(),
            rule_form: RuleForm::default(),
            rule_move_labels: Vec::new(),
            rule_move_wires: Vec::new(),
            palette_rows: Vec::new(),
            undo_stack: Vec::new(),
            drafts: Vec::new(),
            foreign_drafts: Vec::new(),
            showing_drafts: false,
            outbox: Vec::new(),
            showing_outbox: false,
            unified: Vec::new(),
            showing_unified: false,
            search_focused: false,
            pending_chord: None,
            // The settings fields show the loaded values from the first
            // frame, not from the first config-change event.
            poll_seconds: config.poll_seconds.to_string(),
            send_delay: config.send_delay_seconds.to_string(),
            watch_generation: 0,
            watching: false,
            dbus: None,
            config,
            search: String::new(),
            expanded_quotes: std::collections::HashSet::new(),
            results: Vec::new(),
            searching: false,
        };
        // libcosmic starts its own nav bar shown; ours replaces it.
        model.sync_sidebar();
        model
    }

    /// libcosmic's nav bar must stay off, or it pads an empty slot beside
    /// ours. It starts shown, and widening a window it opened while narrow
    /// shows it again, so this is re-asserted whenever the window changes.
    fn sync_sidebar(&mut self) {
        if self.core.nav_bar_active() {
            self.core.nav_bar_set_toggled(false);
        }
        self.sidebar_open = sidebar_shown(
            self.core.is_condensed(),
            &mut self.sidebar_shown,
            &mut self.sidebar_shown_condensed,
        );
    }

    /// The sidebar and the column edge that resizes it, sliding as one.
    ///
    /// It carries the gap libcosmic's nav slot used to put around it — 8px to
    /// the list (the window border's width on a narrow window) and the
    /// border's width below — so the gap slides with it. libcosmic pads the
    /// left of the whole view by the border's width.
    fn sidebar_view(&self) -> Element<'_, Message> {
        let sidebar = crate::ui::sidebar::Sidebar {
            accounts: &self.accounts,
            selected_account: self.selected_account.as_deref(),
            folders: &self.folders,
            selected_folder: self.selected_folder,
            unread: &self.unread,
            drafts: self.drafts.len() + self.foreign_drafts.len(),
            showing_drafts: self.showing_drafts,
            outbox: self.outbox.len(),
            showing_outbox: self.showing_outbox,
            // Two mailboxes are what make a merged view a view; with one it is
            // the inbox with an extra name.
            offer_unified: self.accounts.iter().filter(|a| a.mail.is_some()).count() >= 2,
            showing_unified: self.showing_unified,
        }
        .view();

        let window = &self.core.window;
        let border =
            f32::from(
                window
                    .border_padding
                    .unwrap_or(if window.is_maximized { 8 } else { 7 }),
            );
        let gap = cosmic::iced::Padding::ZERO
            .right(if self.core.is_condensed() {
                border
            } else {
                8.0
            })
            .bottom(border);

        widget::row::with_capacity(2)
            .push(
                widget::container(sidebar)
                    .width(Length::Fixed(self.sidebar_width))
                    .height(Length::Fill),
            )
            .push(crate::ui::column_handle(Message::SplitPressed(
                Split::Sidebar,
            )))
            .apply(widget::container)
            .padding(gap)
            .apply(reveal)
            .open(self.sidebar_open)
            .into()
    }

    /// Says something transient to the user, wherever they are looking.
    ///
    /// Also mirrors into the status line, which the Accounts drawer still
    /// renders inline — sync progress reads better as standing text there.
    fn say(&mut self, text: impl Into<String>) {
        let text = text.into();
        self.status = Some(text.clone());
        self.pending_toasts.push(text);
    }

    /// Turns this turn's sayings into toasts, returning the expiry tasks —
    /// which must reach the runtime, or a toast never leaves on its own.
    fn flush_toasts(&mut self) -> Task<Message> {
        let tasks: Vec<Task<Message>> = self
            .pending_toasts
            .drain(..)
            .map(|text| {
                self.toasts
                    .push(widget::Toast::new(text))
                    .map(cosmic::Action::App)
            })
            .collect();
        Task::batch(tasks)
    }

    /// The message handler proper — `update` wraps it so every status
    /// write in here is announced exactly once per turn.
    #[allow(clippy::too_many_lines)]
    fn dispatch(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Ignored => Task::none(),

            Message::LaunchUrl(url) => {
                if let Err(why) = open::that_detached(&url) {
                    tracing::warn!(url, %why, "could not open the link");
                }
                Task::none()
            }

            Message::ToggleContextPage(page) => {
                if self.context_page == page {
                    self.core.toggle_show_context();
                } else {
                    self.context_page = page;
                    self.core.set_show_context(true);
                }
                Task::none()
            }

            Message::AccountSelected(id) => {
                if self.selected_account.as_deref() == Some(id.as_str()) {
                    return Task::none();
                }
                self.remember(|config| config.last_account = id.clone());
                self.selected_account = Some(id);
                // Retire the old account's watch: its thread cannot be
                // cancelled, but its result now carries a stale generation and
                // will be dropped on arrival.
                self.watch_generation += 1;
                self.watching = false;
                // The entries name folders and hold messages of the account
                // being left; applying one to the next account would file its
                // mail somewhere it has never been.
                self.undo_stack.clear();
                self.clear_mailbox_state();
                self.rebuild_connection();
                Task::batch([
                    self.load_cached_folders(),
                    self.reload_drafts(),
                    self.reload_outbox(),
                    self.sync_now(),
                ])
            }

            Message::SyncNow => self.sync_now(),

            Message::Poll => {
                // A poll is not a command. If a pass is already running, or
                // there is nothing to sync, it does nothing at all — and it
                // never clears a status line the user is in the middle of
                // reading, which is what makes an automatic check different
                // from the button.
                //
                // Every account's due sends go on every poll, whatever the
                // sidebar shows: a message queued in one account is not
                // waiting for the user to look at that account again.
                let drain = Self::drain_due_now();
                if self.syncing || self.connection.is_none() {
                    return drain;
                }
                Task::batch([self.sync_now(), drain])
            }

            Message::SyncFinished(result) => {
                self.syncing = false;
                match *result {
                    Ok(report) => {
                        // A pass that found nothing says nothing. An automatic
                        // check that overwrites the status line every two
                        // minutes with "0 new" trains the user to ignore it.
                        if report.is_worth_reporting() {
                            self.say(summarise(&report));
                        }
                        // Folders come from the server, so this is also how a
                        // newly created mailbox appears.
                        //
                        // The selection is a position in the list being
                        // replaced, so it is carried across by wire name: a
                        // folder the new list gains ahead of it — the first
                        // sync's list over the cached one, a folder created
                        // elsewhere — would otherwise hand the selection, and
                        // with it Rename and Delete, to a different folder.
                        if !report.folders.is_empty() {
                            let open = self.current_folder().map(|folder| folder.wire_name.clone());
                            self.folders = report.folders;
                            if let Some(connection) = self.connection.clone() {
                                let folders = self.folders.clone();
                                self.refresh_scopes(&connection, Some(&folders));
                            }
                            self.selected_folder = open
                                .and_then(|wire| {
                                    self.folders
                                        .iter()
                                        .position(|folder| folder.wire_name == wire)
                                })
                                .or_else(|| self.restore_folder());
                        }
                        Task::batch([
                            self.reload_conversations(),
                            self.reload_outbox(),
                            // The pass may have brought in another device's
                            // drafts.
                            self.reload_drafts(),
                            if self.showing_unified {
                                self.reload_unified()
                            } else {
                                Task::none()
                            },
                            // Edits and discards made while offline reach the
                            // server's Drafts folder on the same schedule as
                            // every other queued write.
                            self.sweep_drafts_now(),
                            // Filters run over what the pass just brought in.
                            self.apply_rules_now(),
                            // And anything snoozed past its time comes back.
                            self.wake_snoozed_now(),
                            // The first successful sync proves the connection
                            // works; that is the moment to park the watch.
                            self.start_watch(),
                        ])
                    }
                    Err(why) => {
                        self.say(fl!("sync-failed", reason = why));
                        Task::none()
                    }
                }
            }

            Message::FolderSelected(index) => {
                self.showing_drafts = false;
                self.showing_unified = false;
                if self.selected_folder == Some(index) {
                    return Task::none();
                }
                self.selected_folder = Some(index);
                self.selected_conversation = None;
                self.opened = None;
                self.reader_error = None;
                if let Some(folder) = self.current_folder().cloned() {
                    self.remember(|config| config.last_folder = folder.wire_name);
                }
                Task::batch([self.reload_conversations(), self.update_title()])
            }

            Message::ConversationsLoaded(result) => {
                self.loading_conversations = false;
                match result {
                    Ok((conversations, labels)) => {
                        self.list_error = None;
                        if let Some(folder) = self.current_folder() {
                            self.unread.insert(
                                folder.wire_name.clone(),
                                conversations.iter().filter(|c| c.unread).count(),
                            );
                        }
                        // The selection is an *index* into a list that just
                        // changed underneath it, so it cannot be kept as it
                        // is — but the conversation it pointed at usually
                        // still exists, one row up or down, and dropping the
                        // selection outright left the reader showing a
                        // message that nothing was selecting. Every action
                        // that needs a selection — label, move, snooze —
                        // then did nothing at all, silently, while the user
                        // was looking at the message they meant it for. A
                        // reload happens on its own after a sync, so this
                        // arrived without anybody touching anything.
                        //
                        // The thread id survives the reload, so the selection
                        // is re-found by identity rather than by position.
                        let was = self
                            .selected_conversation
                            .and_then(|index| self.conversations.get(index))
                            .map(|conversation| conversation.thread_id.clone());

                        self.conversations = conversations;
                        self.conversation_labels = labels;
                        self.selected_conversation = was.and_then(|thread| {
                            self.conversations
                                .iter()
                                .position(|conversation| conversation.thread_id == thread)
                        });

                        // Gone for good — filed elsewhere, or deleted on
                        // another device. The reader stops showing it rather
                        // than keeping a message on screen that the list no
                        // longer has a row for.
                        if self.selected_conversation.is_none() {
                            self.opened = None;
                            self.reader_error = None;
                        }
                    }
                    Err(why) => {
                        self.conversations.clear();
                        self.conversation_labels.clear();
                        self.list_error = Some(why);
                    }
                }
                Task::none()
            }

            Message::ConversationSelected(index) => {
                self.selected_conversation = Some(index);
                // The draft stays. Clicking another conversation to check
                // something while writing a reply is normal, and losing what
                // was typed for it would be indefensible — the composer is
                // restored the moment the reader is not showing.
                self.reader_error = None;
                self.open_selected()
            }

            Message::OpenInCalendar => {
                // The account the invitation arrived in, which is the one a
                // reply has to go out from — not whichever is selected now.
                let Some((invitation, account_id, sender)) = self.target().and_then(|target| {
                    let opened = target.opened?;
                    Some((
                        opened.invitation.clone()?,
                        target.connection.account_id.clone(),
                        crate::scheduling::sender_of(&opened.message),
                    ))
                }) else {
                    return Task::none();
                };
                let Some(conn) = self.dbus.clone() else {
                    self.say(fl!("calendar-not-running"));
                    return Task::none();
                };
                cosmic::task::future(async move {
                    Message::InvitationDelivered(
                        crate::scheduling::deliver_invitation(
                            &conn,
                            invitation.ics,
                            account_id,
                            sender,
                        )
                        .await,
                    )
                })
            }

            Message::InvitationDelivered(result) => {
                use crate::scheduling::Delivered;
                self.say(match result {
                    Ok(Delivered::Accepted) => fl!("invitation-in-calendar"),
                    Ok(Delivered::Refused) => fl!("invitation-refused"),
                    // Absence, not an error: the part is still saveable from
                    // the attachment list, and the status says so.
                    Ok(Delivered::NoCalendar) => fl!("calendar-not-running"),
                    Err(why) => fl!("invitation-failed", reason = why),
                });
                Task::none()
            }

            Message::MessageOpened(result) => {
                match *result {
                    Ok(opened) => {
                        self.reader_error = None;
                        let already_read = opened.flags.seen;
                        self.expanded_quotes.clear();
                        self.opened = Some(opened);
                        // Opening a message marks it read, which is what every
                        // mail client does and what users expect. It goes
                        // through the same queued path as the button, so it
                        // reaches the server rather than being a local lie —
                        // and it is a setting, because for somebody using their
                        // inbox as a to-do list, a message losing its unread
                        // mark on a glance is losing a task.
                        if !already_read && self.config.mark_read_on_open {
                            return self.set_flags(|flags| Flags {
                                seen: true,
                                ..flags
                            });
                        }
                    }
                    Err(why) => {
                        self.opened = None;
                        self.reader_error = Some(why);
                    }
                }
                Task::none()
            }

            Message::ToggleRead => {
                let seen = self
                    .target()
                    .and_then(|target| target.opened)
                    .is_some_and(|opened| opened.flags.seen);
                self.set_flags(move |flags| Flags {
                    seen: !seen,
                    ..flags
                })
            }

            Message::ToggleFlagged => {
                let flagged = self
                    .target()
                    .and_then(|target| target.opened)
                    .is_some_and(|opened| opened.flags.flagged);
                self.set_flags(move |flags| Flags {
                    flagged: !flagged,
                    ..flags
                })
            }

            Message::Archive => self.move_selected(SpecialUse::Archive),
            Message::Delete => self.move_selected(SpecialUse::Trash),

            Message::Mutated(result) => {
                match *result {
                    Ok(Some(entry)) => {
                        self.undo_stack.push(entry);
                        if self.undo_stack.len() > UNDO_DEPTH {
                            self.undo_stack.remove(0);
                        }
                    }
                    Ok(None) => {}
                    Err(why) => self.say(why),
                }
                self.reload_conversations()
            }
            Message::Undone(result) => {
                match result {
                    Ok(what) => self.say(fl!("undone", what = what)),
                    Err(why) => self.say(fl!("undo-failed", reason = why)),
                }
                self.reload_conversations()
            }

            Message::MailFormStart(id) => {
                self.mail_form = self.accounts.iter().find(|a| a.id == id).map(MailForm::new);
                self.add_form = None;
                self.context_page = ContextPage::Accounts;
                self.core.set_show_context(true);
                Task::none()
            }
            Message::MailFormServer(edit) => self.with_form(|form| form.servers.edit(edit)),
            Message::MailFormPasswordChanged(password) => {
                self.with_form(|form| form.password = password)
            }
            Message::MailFormFromAddressChanged(address) => {
                // The no-network half of discovery runs on every keystroke, so
                // a recognised provider fills the form in as soon as the
                // domain is typed. The registry first — it knows the protocol
                // and the JMAP URL, which the table does not.
                let provider = mail::provider_settings(&address);
                let known = mail::known_settings(&address);
                self.with_form(|form| {
                    form.from_address = address;
                    if form.servers.host.trim().is_empty() {
                        if let Some(endpoint) = provider {
                            form.apply_endpoint(&endpoint);
                        } else if let Some(found) = known {
                            form.apply(&found);
                        }
                    }
                })
            }
            Message::MailFormFromNameChanged(name) => self.with_form(|form| form.from_name = name),
            Message::MailFormAliasInputChanged(text) => {
                self.with_form(|form| form.alias_input = text)
            }
            Message::MailFormAliasAdded => {
                // Not through with_form: that helper clears the error after
                // the edit, and "that is not an address" must survive it.
                if let Some(form) = self.mail_form.as_mut() {
                    // `Name <address>` or a bare address; the substrate fills
                    // a missing name in with the primary's when it lists
                    // identities.
                    let input = form.alias_input.trim();
                    let (name, address) = match (input.rfind('<'), input.rfind('>')) {
                        (Some(open), Some(close)) if open < close => (
                            input[..open].trim().to_owned(),
                            input[open + 1..close].trim().to_owned(),
                        ),
                        _ => (String::new(), input.to_owned()),
                    };
                    if !address.contains('@') {
                        form.error = Some(fl!("alias-needs-address"));
                    } else if form
                        .aliases
                        .iter()
                        .any(|alias| alias.address.eq_ignore_ascii_case(&address))
                    {
                        form.alias_input.clear();
                    } else {
                        form.aliases
                            .push(cosmic_pim_accounts::Alias { name, address });
                        form.alias_input.clear();
                        form.error = None;
                    }
                }
                Task::none()
            }
            Message::MailFormAliasRemoved(index) => self.with_form(|form| {
                if index < form.aliases.len() {
                    form.aliases.remove(index);
                }
            }),
            Message::PaletteQueryChanged(query) => {
                if let Some((text, selected)) = self.palette.as_mut() {
                    *text = query;
                    // The list under the cursor just changed; keeping the old
                    // position would highlight an unrelated row.
                    *selected = 0;
                }
                self.refresh_palette_rows();
                Task::none()
            }
            Message::PaletteSubmitted => {
                let action = self
                    .palette_rows
                    .get(self.palette.as_ref().map_or(0, |(_, s)| *s))
                    .map(|(action, _)| *action);
                match action {
                    Some(action) => self.update(Message::PaletteInvoked(action)),
                    None => Task::none(),
                }
            }
            Message::PaletteInvoked(action) => {
                // Closed before dispatch, so an action that opens something —
                // the composer, a context page — is not immediately covered by
                // the palette it came from.
                self.palette = None;
                self.act(action)
            }
            Message::AddFormStart => {
                self.add_form = Some(AddForm::default());
                self.mail_form = None;
                self.context_page = ContextPage::Accounts;
                self.core.set_show_context(true);
                Task::none()
            }
            Message::AddFormCancel => {
                self.add_form = None;
                Task::none()
            }
            Message::AddFormNameChanged(name) => self.with_add_form(|form| form.name = name),
            Message::AddFormEmailChanged(email) => {
                // The registry answers without a network, so the form can say
                // "this one signs in with the browser" as soon as the domain
                // is typed.
                let provider = mail::provider_note(&email);
                self.with_add_form(|form| {
                    // Servers named for one domain are not another's: a
                    // different domain starts again from finding them.
                    if domain_of(&email) != form.domain() {
                        form.servers = None;
                    }
                    form.email = email;
                    form.provider = provider;
                })
            }
            Message::AddFormPasswordChanged(password) => {
                self.with_add_form(|form| form.password = password)
            }
            Message::AddFormServer(edit) => self.with_add_form(|form| {
                if let Some(servers) = form.servers.as_mut() {
                    servers.edit(edit);
                }
            }),
            Message::AddFormConfirm => self.confirm_add(),
            Message::AddFormFinished(result) => self.add_finished(*result),
            // Removed here, an account GNOME Online Accounts keeps comes back
            // at the next link; it is removed where it is kept.
            Message::AccountRemove(id) if self.is_online_account(&id) => {
                self.update(Message::AccountManageElsewhere(id))
            }
            Message::AccountManageElsewhere(id) => {
                let window = crate::handoff::manage_accounts(self.accounts_window);
                if let Err(why) = crate::handoff::start(window) {
                    tracing::info!(%why, "no Accounts window to manage an online account in");
                    let name = self
                        .accounts
                        .iter()
                        .find(|account| account.id == id)
                        .map_or(id, |account| account.display_name.clone());
                    self.say(fl!("online-account-kept-elsewhere", name = name));
                }
                Task::none()
            }
            Message::AccountRemove(id) => {
                let name = self
                    .accounts
                    .iter()
                    .find(|account| account.id == id)
                    .map_or_else(|| id.clone(), |account| account.display_name.clone());
                // Said before, not discovered after: nothing sends from an
                // account that is gone, and the messages would wait for good.
                let root = self
                    .connection
                    .as_ref()
                    .map_or_else(cosmic_pim_mail::maildir::default_root, |connection| {
                        connection.root.clone()
                    });
                let queued = mail::queued_count(&root, &id);
                self.update(Message::FolderDialogOpened(FolderDialog::RemoveAccount {
                    id,
                    name,
                    queued,
                }))
            }
            Message::SignInStarted(provider_id) => self.sign_in(&provider_id),
            Message::SignInFinished(result) => {
                self.signing_in = false;
                match *result {
                    Ok(signed_in) => {
                        self.add_form = None;
                        self.accounts = load_accounts();
                        // Said, because the account is not the one typed:
                        // the browser signed in another of the user's
                        // accounts, and that is the one now added.
                        if signed_in.is_other_address() {
                            self.say(fl!(
                                "sign-in-other-address",
                                address = signed_in.address.clone(),
                                typed = signed_in.typed.clone()
                            ));
                        }
                        // Straight into the new account: the sign-in was the
                        // whole point of the visit.
                        self.update(Message::AccountSelected(signed_in.account_id))
                    }
                    Err(why) => {
                        let why = fl!("sign-in-failed", reason = why);
                        match self.add_form.as_mut() {
                            Some(form) => form.error = Some(why),
                            None => self.say(why),
                        }
                        Task::none()
                    }
                }
            }
            Message::MailFormDiscover => self.discover_settings(),
            Message::MailFormDiscovered(result) => {
                if let Some(form) = self.mail_form.as_mut() {
                    form.discovering = false;
                    match *result {
                        Ok(found) => form.apply(&found),
                        Err(why) => form.error = Some(why),
                    }
                }
                Task::none()
            }
            Message::MailFormCancel => {
                self.mail_form = None;
                Task::none()
            }
            Message::MailFormSave => self.save_form(),

            Message::Compose => self.compose(false, |_, from| cosmic_pim_mail::Draft::new(from)),
            Message::Reply { all } => self.compose(true, move |opened, from| match opened {
                Some(opened) => cosmic_pim_mail::Draft::reply(&opened.message, from, all),
                None => cosmic_pim_mail::Draft::new(from),
            }),
            Message::Forward => self.compose(true, |opened, from| match opened {
                Some(opened) => cosmic_pim_mail::Draft::forward(&opened.message, from),
                None => cosmic_pim_mail::Draft::new(from),
            }),

            Message::ComposeFromSelected(index) => self.with_composer(|c| {
                if let Some(from) = c.scope.connection.identities.get(index).cloned() {
                    c.draft.from = from;
                }
            }),
            Message::OpenAccounts => self.act(Action::Accounts),
            Message::SetUpAccount => {
                // The desktop's Accounts window, where an account is added
                // for the whole suite. Without it installed, this window's
                // own form does the same job.
                let window = crate::handoff::add_account(self.accounts_window);
                if let Err(why) = crate::handoff::start(window) {
                    tracing::info!(%why, "no Accounts window; using the built-in form");
                    return self.update(Message::OpenAccounts);
                }
                Task::none()
            }
            Message::AccountsFileCheck => self.accounts_file_check(),
            Message::OpenAttachment(index) => self.open_attachment(index),
            Message::ShowSender(address) => {
                let circle = crate::handoff::show_person(self.contacts_app, &address);
                if let Err(why) = crate::handoff::start(circle) {
                    self.say(fl!("contacts-app-missing", reason = why.to_string()));
                }
                Task::none()
            }
            Message::AttachmentStaged(Ok(path)) => {
                if let Err(why) = open::that_detached(&path) {
                    self.say(fl!("attachment-open-failed", reason = why.to_string()));
                }
                Task::none()
            }
            Message::AttachmentStaged(Err(why)) => {
                self.say(match why {
                    mail::NotOpened::NotOffered(name) => {
                        fl!("attachment-not-offered", name = name)
                    }
                    mail::NotOpened::Disguised(name) => fl!("attachment-disguised", name = name),
                    mail::NotOpened::Failed(reason) => {
                        fl!("attachment-open-failed", reason = reason)
                    }
                });
                Task::none()
            }
            Message::ComposeShowCc => self.with_composer(|c| c.show_cc = true),
            Message::ComposeToChanged(text) => {
                let book = self.address_book.clone();
                self.with_composer(|c| c.type_recipients(RecipientField::To, text, &book))
            }
            Message::ComposeCcChanged(text) => {
                let book = self.address_book.clone();
                self.with_composer(|c| c.type_recipients(RecipientField::Cc, text, &book))
            }
            Message::ComposeBccChanged(text) => {
                let book = self.address_book.clone();
                self.with_composer(|c| c.type_recipients(RecipientField::Bcc, text, &book))
            }
            Message::ComposeSuggestionPicked(index) => {
                let Some(field) = self
                    .composer_mut()
                    .and_then(|composer| composer.accept_suggestion(index))
                else {
                    return Task::none();
                };
                // Back into the field, after what was just written: picking
                // with the pointer took the cursor out of it, and the next
                // recipient is typed where this one ended.
                let id = match field {
                    RecipientField::To => crate::ui::COMPOSE_TO_ID.clone(),
                    RecipientField::Cc => crate::ui::COMPOSE_CC_ID.clone(),
                    RecipientField::Bcc => crate::ui::COMPOSE_BCC_ID.clone(),
                };
                Task::batch([
                    widget::text_input::focus(id.clone()),
                    widget::text_input::move_cursor_to_end(id),
                ])
            }
            Message::AddressBookLoaded(book) => {
                self.address_book = book;
                Task::none()
            }
            Message::ComposeSubjectChanged(text) => {
                let edited = self.with_composer(|c| c.draft.subject = text);
                // The window is named after the subject, so a window list is
                // useful while three replies are open. Retitled as it is
                // typed, because a title that lags is a title that lies.
                let (Some(id), Some(composer)) = (self.routed, self.composer()) else {
                    return edited;
                };
                let title = compose_title(&composer.draft.subject);
                Task::batch([edited, self.set_window_title(title, id)])
            }
            Message::ComposeBodyAction(action) => {
                self.with_composer(|composer| composer.edit(*action))
            }
            Message::ComposeCancel => self.finish_composing(true),
            Message::ComposeDiscard => self.finish_composing(false),

            // Dispatched here rather than in `update` so that anything which
            // reaches `dispatch` directly is routed the same way. The task is
            // wrapped straight back up: a send started in one composer lands
            // in that composer, whichever window has focus when the answer
            // arrives.
            Message::InWindow(id, inner) => {
                let previous = self.routed.replace(id);
                let task = self.dispatch(*inner);
                self.routed = previous;
                task.map(move |action| match action {
                    cosmic::Action::App(message) => {
                        cosmic::Action::App(Message::InWindow(id, Box::new(message)))
                    }
                    // Framework messages belong to the framework, not to a
                    // window of ours.
                    other => other,
                })
            }
            Message::InWindowIfDetached(id, inner) => {
                if self.windows.contains_key(&id) {
                    return self.dispatch(Message::InWindow(id, inner));
                }
                self.dispatch(*inner)
            }
            Message::Detach => self.detach_opened(),
            Message::WindowOpened(id) => {
                // Ask what state it opened in: a window that the compositor
                // tiled or maximized on the way up has to draw the corners it
                // actually has.
                let state = window::is_maximized(id).map(move |maximized| {
                    cosmic::Action::App(Message::WindowMaximizedChanged(id, maximized))
                });

                // And put the cursor where the writing starts. A composer that
                // opens with nothing focused has to be clicked before it can
                // be typed into, which is a click every mail client saves you.
                //
                // Here rather than in `open_composer`, because a widget has to
                // exist before it can be focused and at that point the window
                // has only been asked for.
                //
                // A new message gets the cursor in To, a reply gets it in the
                // body — which is where the writing actually starts when the
                // recipient is already filled in.
                //
                // The body could not take it before. Giving libcosmic's
                // `text_editor` an id — the only way to name it for a focus
                // operation — panics the moment any widget operation reaches
                // it: "Downcast on stateless state", in the wrapper's
                // `operate`. Nib's editor is a widget with real state and a
                // real `operate`, so a reply now opens focused where it should
                // rather than unfocused because the alternative crashed.
                let focus = match self.windows.get(&id) {
                    Some(Detached::Compose(composer)) if composer.to.trim().is_empty() => {
                        widget::text_input::focus(crate::ui::COMPOSE_TO_ID.clone())
                    }
                    Some(Detached::Compose(_)) => nib::focus(crate::ui::COMPOSE_BODY_ID.clone()),
                    _ => Task::none(),
                };

                Task::batch([state, focus])
            }
            Message::WindowCloseRequested(id) => {
                // Ours to close, because a detached window is opened with
                // `exit_on_close_request` off so that a draft can be kept
                // first. The main window's close is the framework's, and
                // taking it here would be closing it twice.
                if self.windows.contains_key(&id) {
                    return self.close_window(id);
                }
                Task::none()
            }
            Message::WindowClosed(id) => {
                // The window is already gone, so there is nothing to close and
                // nothing to save that `WindowCloseRequested` did not already
                // save. This is the model catching up.
                self.windows.remove(&id);
                self.maximized.remove(&id);
                self.forget_window_dialog(id);
                Task::none()
            }
            Message::WindowsClosing => {
                self.save_open_drafts();
                Task::none()
            }
            Message::WindowResized(id) => window::is_maximized(id).map(move |maximized| {
                cosmic::Action::App(Message::WindowMaximizedChanged(id, maximized))
            }),
            Message::WindowMaximizedChanged(id, maximized) => {
                if maximized {
                    self.maximized.insert(id);
                } else {
                    self.maximized.remove(&id);
                }
                Task::none()
            }
            Message::WindowDrag => self.core.drag(self.routed),
            Message::WindowToggleMaximize => self.core.toggle_maximize(self.routed),
            Message::WindowMinimize => self.core.minimize(self.routed),
            Message::DraftsLoaded(drafts, foreign) => {
                self.drafts = drafts;
                self.foreign_drafts = foreign;
                Task::none()
            }
            Message::ShowUnified => {
                self.showing_unified = !self.showing_unified;
                if self.showing_unified {
                    self.showing_drafts = false;
                    self.showing_outbox = false;
                    self.selected_conversation = None;
                    self.opened = None;
                    self.reader_error = None;
                    return self.reload_unified();
                }
                Task::none()
            }
            Message::UnifiedLoaded(unified) => {
                self.unified = unified;
                Task::none()
            }
            Message::UnifiedOpened(index) => self.open_unified(index),
            Message::ShowOutbox => {
                self.showing_outbox = !self.showing_outbox;
                if self.showing_outbox {
                    self.showing_drafts = false;
                    self.showing_unified = false;
                    self.selected_conversation = None;
                    self.opened = None;
                    self.reader_error = None;
                }
                self.reload_outbox()
            }
            Message::OutboxLoaded(queued) => {
                self.outbox = queued;
                Task::none()
            }
            Message::QueuedRetried(id) => {
                if let Some(connection) = self.connection.as_ref()
                    && let Err(why) = mail::retry_queued(connection, &id)
                {
                    self.say(why);
                }
                // Due now, and sent now rather than waiting out a backoff the
                // user has just overridden — or a sync already running, which
                // drained before this was due.
                Task::batch([self.reload_outbox(), Self::drain_due_now()])
            }
            Message::QueuedDiscarded(id) => {
                let Some(name) = self
                    .outbox
                    .iter()
                    .find(|queued| queued.id == id)
                    .map(cosmic_pim_mail::outbox::Queued::describe)
                else {
                    return Task::none();
                };
                self.update(Message::FolderDialogOpened(FolderDialog::DiscardQueued {
                    id,
                    name,
                }))
            }
            Message::QueuedEdited(id) => {
                // The same take-back an undo does: the message leaves the
                // queue unless it already went, and comes back to a composer.
                let Some(scope) = self.main_scope() else {
                    return Task::none();
                };
                cosmic::task::future(async move {
                    let connection = scope.connection.clone();
                    let result =
                        tokio::task::spawn_blocking(move || mail::cancel_send(&connection, &id))
                            .await
                            .unwrap_or_else(|why| Err(why.to_string()));
                    Message::SendCancelled(Box::new((scope, result)))
                })
            }
            Message::WatchEnded {
                generation,
                outcome,
            } => self.watch_ended(generation, outcome),
            Message::ConfigChanged(config) => {
                // Not while a drag is in flight: the write this app is about
                // to make would arrive back as a change and fight the pointer.
                if self.dragging.is_none() {
                    self.sidebar_width = config.sidebar_width();
                    self.list_width = config.list_width();
                }
                self.poll_seconds = config.poll_seconds.to_string();
                self.send_delay = config.send_delay_seconds.to_string();
                self.config = config;
                Task::none()
            }
            Message::PollSecondsChanged(text) => {
                // The field holds text so a half-typed number is not rejected
                // mid-keystroke; only a whole one reaches the setting.
                if let Ok(seconds) = text.trim().parse::<u32>() {
                    self.remember(|config| config.poll_seconds = seconds);
                }
                self.poll_seconds = text;
                Task::none()
            }
            Message::MarkReadOnOpenChanged(on) => {
                self.remember(|config| config.mark_read_on_open = on);
                Task::none()
            }
            Message::ToggleQuote(index) => {
                let expanded = self.expanded_quotes_mut();
                if !expanded.remove(&index) {
                    expanded.insert(index);
                }
                Task::none()
            }
            Message::SearchFocused => {
                self.search_focused = true;
                Task::none()
            }
            Message::SearchUnfocused => {
                self.search_focused = false;
                Task::none()
            }
            Message::KeyPressed(modifiers, key, physical) => {
                self.key_pressed(&modifiers, &key, physical.as_ref())
            }
            Message::Act(action) => self.act(action),
            Message::SplitPressed(split) => {
                self.dragging = Some(Drag {
                    split,
                    origin: match split {
                        Split::Sidebar => self.sidebar_width,
                        Split::List => self.list_width,
                    },
                    from_x: None,
                });
                Task::none()
            }
            Message::SplitMoved(x) => {
                if let Some(drag) = self.dragging.as_mut() {
                    // The first move fixes the reference point, so the edge
                    // stays under the pointer rather than jumping to it.
                    let from = *drag.from_x.get_or_insert(x);
                    let wanted = drag.origin + (x - from);
                    let (range, target) = match drag.split {
                        Split::Sidebar => (crate::config::SIDEBAR_WIDTH, &mut self.sidebar_width),
                        Split::List => (crate::config::LIST_WIDTH, &mut self.list_width),
                    };
                    #[allow(clippy::cast_precision_loss, reason = "a width in pixels")]
                    let clamped = wanted.clamp(*range.start() as f32, *range.end() as f32);
                    *target = clamped;
                }
                Task::none()
            }
            Message::SplitReleased => {
                // Written once, at the end. A config write per frame of a drag
                // would be a file rewrite per pointer event, and every other
                // process watching the key would hear all of them.
                if let Some(drag) = self.dragging.take() {
                    #[allow(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "a width in pixels, already clamped to a small positive range"
                    )]
                    match drag.split {
                        Split::Sidebar => {
                            let width = self.sidebar_width as u32;
                            self.remember(|config| config.sidebar_width = width);
                        }
                        Split::List => {
                            let width = self.list_width as u32;
                            self.remember(|config| config.list_width = width);
                        }
                    }
                }
                Task::none()
            }
            Message::ToastClosed(id) => {
                self.toasts.remove(id);
                Task::none()
            }

            Message::ShowDrafts => {
                self.showing_drafts = !self.showing_drafts;
                if self.showing_drafts {
                    self.showing_outbox = false;
                    self.showing_unified = false;
                    self.selected_conversation = None;
                    self.opened = None;
                    self.reader_error = None;
                }
                Task::none()
            }
            Message::SearchChanged(text) => {
                self.search = text;
                self.run_search()
            }
            Message::SearchFinished(results) => {
                self.searching = false;
                self.results = results;
                Task::none()
            }
            Message::SearchCleared => {
                self.search.clear();
                self.results.clear();
                Task::none()
            }
            Message::HitOpened(index) => self.open_hit(index),

            Message::ImportMbox => cosmic::task::future(async move {
                let picked = cosmic::dialog::file_chooser::open::Dialog::new()
                    .title(fl!("choose-mbox"))
                    .open_file()
                    .await
                    .ok()
                    .and_then(|response| response.url().to_file_path().ok());
                Message::MboxPicked(picked)
            }),
            Message::MboxPicked(path) => {
                let (Some(path), Some(connection), Some(folder)) = (
                    path,
                    self.connection.clone(),
                    self.current_folder().cloned(),
                ) else {
                    return Task::none();
                };
                self.say(fl!("importing"));
                cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        mail::import_mbox(&connection, &folder, &path)
                    })
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
                    Message::MboxImported(result)
                })
            }
            Message::MboxImported(result) => {
                match result {
                    Ok((imported, skipped)) => {
                        self.say(if skipped > 0 {
                            fl!("imported-some", imported = imported, skipped = skipped)
                        } else {
                            fl!("imported", imported = imported)
                        });
                        // The upload is done; the pull is what makes them
                        // appear.
                        return self.sync_now();
                    }
                    Err(why) => self.say(why),
                }
                Task::none()
            }
            Message::ExportMessage => {
                let Some((connection, folder, uid)) = self
                    .target()
                    .map(|target| (target.connection.clone(), target.folder.clone(), target.uid))
                else {
                    return Task::none();
                };
                cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        mail::export_message(&connection, &folder, uid)
                    })
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
                    Message::MessageExported(result)
                })
            }
            Message::MessageExported(result) => {
                self.say(match result {
                    Ok(path) => fl!("attachment-saved", path = path.display().to_string()),
                    Err(why) => fl!("attachment-not-saved", reason = why),
                });
                Task::none()
            }
            Message::Unsubscribe => self.unsubscribe(),
            Message::Unsubscribed(result) => {
                self.say(match result {
                    Ok(()) => fl!("unsubscribed"),
                    Err(why) => fl!("unsubscribe-failed", reason = why),
                });
                Task::none()
            }
            Message::PgpKeyImport(index) => {
                let Some((connection, folder, uid)) = self
                    .target()
                    .map(|target| (target.connection.clone(), target.folder.clone(), target.uid))
                else {
                    return Task::none();
                };
                cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        mail::import_pgp_key(&connection, &folder, uid, index)
                    })
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
                    Message::PgpKeyImported(Box::new(result))
                })
            }
            Message::PgpKeyImported(result) => {
                match *result {
                    Ok(address) => {
                        self.say(fl!("pgp-key-imported", address = address));
                        // The verdict may have just changed from "unknown
                        // signer" to "verified"; reopen so the reader says so.
                        return self.open_selected();
                    }
                    Err(why) => self.say(why),
                }
                Task::none()
            }
            Message::SaveAttachment(index) => self.save_attachment(index),
            Message::AttachmentSaved(result) => {
                self.say(match result {
                    // Where it *landed*: the name is sanitised and a collision
                    // gets a counter, so naming the folder would be unhelpful
                    // if the file is actually `report (3).pdf`.
                    Ok(path) => fl!("attachment-saved", path = path.display().to_string()),
                    Err(why) => fl!("attachment-not-saved", reason = why),
                });
                Task::none()
            }
            Message::AttachFile => cosmic::task::future(async move {
                let dialog =
                    cosmic::dialog::file_chooser::open::Dialog::new().title(fl!("choose-files"));
                match dialog.open_files().await {
                    Ok(response) => Message::FilePicked(Ok(response
                        .urls()
                        .iter()
                        .filter_map(|url| url.to_file_path().ok())
                        .collect())),
                    // Cancelling is not a failure and must not be reported as
                    // one; anything else is, because a portal that is missing
                    // or refused looks identical to "nothing happened"
                    // otherwise, and the user presses the button again.
                    Err(cosmic::dialog::file_chooser::Error::Cancelled) => {
                        Message::FilePicked(Ok(Vec::new()))
                    }
                    Err(why) => Message::FilePicked(Err(why.to_string())),
                }
            }),
            Message::FilePicked(paths) => {
                let paths = match paths {
                    Ok(paths) => paths,
                    Err(why) => {
                        return self.with_composer(|composer| {
                            composer.error = Some(fl!("no-file-dialog", reason = why));
                        });
                    }
                };
                for path in paths {
                    match cosmic_pim_mail::compose::Attachment::from_path(&path) {
                        Ok(attachment) => {
                            if let Some(composer) = self.composer_mut() {
                                composer.draft.attachments.push(attachment);
                            }
                        }
                        Err(why) => {
                            if let Some(composer) = self.composer_mut() {
                                composer.error = Some(why.to_string());
                            }
                        }
                    }
                }
                Task::none()
            }
            Message::AttachmentRemoved(index) => self.with_composer(|composer| {
                if index < composer.draft.attachments.len() {
                    composer.draft.attachments.remove(index);
                }
            }),

            Message::DraftsSwept(result) => {
                // A quiet sweep is the ordinary case and says nothing. What
                // must not be quiet: a draft that is not reaching the server,
                // because "kept on this device" is exactly what mirroring
                // promises is no longer true.
                match *result {
                    Ok(Some(report)) if !report.failed.is_empty() => {
                        let (_, why) = report.failed[0].clone();
                        self.say(fl!("draft-sync-failed", reason = why));
                    }
                    Ok(_) => {}
                    Err(why) => self.say(fl!("draft-sync-failed", reason = why)),
                }
                // The sweep changes which mirrors the server holds, and with
                // it which of them are another device's.
                self.reload_drafts()
            }

            Message::ServerDraftOpened(opened) => {
                let (scope, result) = *opened;
                match result {
                    Ok((id, draft)) => {
                        let mut composer = Composer::new(scope, draft, None);
                        // Carried, so a save here replaces the server copy
                        // rather than leaving a second one beside it.
                        composer.draft_id = Some(id);
                        self.reader_error = None;
                        return self.open_composer(composer);
                    }
                    Err(why) => self.reader_error = Some(why),
                }
                Task::none()
            }

            Message::RuleToggled(index, on) => {
                if let Some(rule) = self.rules.get_mut(index) {
                    rule.enabled = on;
                    self.save_rules_now();
                }
                Task::none()
            }
            Message::RuleDeleted(index) => {
                let Some(rule) = self.rules.get(index) else {
                    return Task::none();
                };
                let name = rule.name.clone();
                self.update(Message::FolderDialogOpened(FolderDialog::DeleteRule {
                    index,
                    name,
                }))
            }
            Message::RuleFormNameChanged(name) => {
                self.rule_form.name = name;
                Task::none()
            }
            Message::RuleFormFieldSelected(index) => {
                self.rule_form.field = index;
                Task::none()
            }
            Message::RuleFormContainsChanged(text) => {
                self.rule_form.contains = text;
                Task::none()
            }
            Message::RuleFormMarkRead(on) => {
                self.rule_form.mark_read = on;
                Task::none()
            }
            Message::RuleFormStar(on) => {
                self.rule_form.star = on;
                Task::none()
            }
            Message::RuleFormDelete(on) => {
                self.rule_form.delete = on;
                Task::none()
            }
            Message::RuleFormMoveSelected(index) => {
                self.rule_form.move_to = index;
                Task::none()
            }
            Message::RuleFormSubmitted => {
                use cosmic_pim_mail::rules::{Actions, Condition, Rule};
                if !self.rule_form.can_add() {
                    return Task::none();
                }
                let contains = self.rule_form.contains.trim().to_owned();
                let field = crate::ui::rules::FIELDS
                    .get(self.rule_form.field)
                    .copied()
                    .unwrap_or(cosmic_pim_mail::rules::Field::Sender);
                // Index 0 of the dropdown is "no move"; the wires start at 1.
                let move_to = self
                    .rule_form
                    .move_to
                    .checked_sub(1)
                    .and_then(|index| self.rule_move_wires.get(index).cloned());
                let name = if self.rule_form.name.trim().is_empty() {
                    // A rule needs a name for its row; the pattern is the
                    // honest default.
                    contains.clone()
                } else {
                    self.rule_form.name.trim().to_owned()
                };
                self.rules.push(Rule {
                    name,
                    conditions: vec![Condition { field, contains }],
                    actions: Actions {
                        move_to,
                        mark_read: self.rule_form.mark_read,
                        star: self.rule_form.star,
                        delete: self.rule_form.delete,
                    },
                    ..Rule::default()
                });
                self.rule_form = RuleForm::default();
                self.save_rules_now();
                Task::none()
            }
            Message::RulesApplied(result) => {
                match *result {
                    Ok(Some(report)) => {
                        // A delivery failure outranks "rules filed n": one is
                        // news about the user's own words not arriving.
                        if let Some((recipient, _)) = report.bounces.first() {
                            self.say(fl!("bounce-arrived", recipient = recipient.clone()));
                        } else if let Some((rule, why)) = report.failures.first() {
                            self.say(fl!(
                                "rule-failed",
                                rule = rule.clone(),
                                reason = why.clone()
                            ));
                        } else if report.matched > 0 {
                            self.say(fl!("rules-applied", count = report.matched));
                        }
                        if report.matched > 0 {
                            // Rules moved or reflagged messages after the
                            // post-sync reload; show the result, not the
                            // moment before it.
                            return Task::batch([
                                self.reload_conversations(),
                                if self.showing_unified {
                                    self.reload_unified()
                                } else {
                                    Task::none()
                                },
                            ]);
                        }
                    }
                    Ok(None) => {}
                    Err(why) => self.say(why),
                }
                Task::none()
            }

            Message::LabelRowsLoaded(result) => {
                match *result {
                    Ok(names) => {
                        self.known_labels = names;
                        self.refresh_label_rows();
                    }
                    Err(why) => self.say(why),
                }
                Task::none()
            }
            Message::LabelQueryChanged(query) => {
                if let Some(FolderDialog::Label {
                    query: field,
                    selected,
                }) = self.folder_dialog.as_mut()
                {
                    *field = query;
                    *selected = 0;
                }
                self.refresh_label_rows();
                Task::none()
            }
            Message::LabelToggled(name, on) => {
                // Optimistically flip the row so the picker answers the
                // click; the reload that follows makes it true.
                if let Some(row) = self
                    .label_rows
                    .iter_mut()
                    .find(|(existing, _)| existing.eq_ignore_ascii_case(&name))
                {
                    row.1 = on;
                } else if on {
                    self.label_rows.push((name.clone(), true));
                }
                if !self
                    .known_labels
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&name))
                {
                    self.known_labels.push(name.clone());
                }
                self.set_label_on_selection(name, on)
            }
            Message::SnoozePicked(preset) => {
                self.folder_dialog = None;
                self.snooze_selected(preset.until_ms())
            }
            Message::SendLater => {
                if self.composer().is_none() {
                    return Task::none();
                }
                self.update(Message::FolderDialogOpened(FolderDialog::SendLater))
            }
            Message::SendLaterPicked(preset) => {
                self.folder_dialog = None;
                self.schedule_send_at(preset.until_ms(), false)
            }
            Message::SendScheduled(result) => match *result {
                Ok(Scheduled {
                    scope,
                    id,
                    not_before_ms,
                    grace,
                }) => {
                    // Queued and durable, so the window has nothing left to
                    // hold — the same rule an immediate send follows.
                    let closed = self.discard_composer();
                    self.say(if grace {
                        fl!(
                            "send-scheduled-grace",
                            seconds = i64::from(self.config.send_delay())
                        )
                    } else {
                        fl!(
                            "send-scheduled-later",
                            when = crate::ui::relative_date_ms(not_before_ms)
                        )
                    });
                    self.undo_stack.push(UndoEntry {
                        description: fl!("undo-send-desc"),
                        reverse: Reverse::CancelSend {
                            id,
                            folders: scope.folders,
                        },
                        connection: scope.connection,
                    });
                    if self.undo_stack.len() > UNDO_DEPTH {
                        self.undo_stack.remove(0);
                    }
                    // A timer for sends going soon; anything further out is
                    // the poll's job, and an in-process timer for tomorrow
                    // would not survive the app closing tonight anyway. It
                    // drains every account rather than syncing the selected
                    // one: the sidebar may be on another account by then, and
                    // a sync already running when it fires would have drained
                    // before the message was due.
                    let wait_ms = not_before_ms - chrono::Utc::now().timestamp_millis();
                    let timer = if (0..5 * 60_000).contains(&wait_ms) {
                        cosmic::task::future(async move {
                            tokio::time::sleep(std::time::Duration::from_millis(
                                u64::try_from(wait_ms).unwrap_or(0) + 1_000,
                            ))
                            .await;
                            Message::DrainDue
                        })
                    } else {
                        Task::none()
                    };
                    Task::batch([closed, self.reload_outbox(), self.reload_drafts(), timer])
                }
                Err(why) => {
                    if let Some(composer) = self.composer_mut() {
                        composer.sending = false;
                        composer.error = Some(why);
                    } else {
                        self.say(why);
                    }
                    Task::none()
                }
            },
            Message::SendCancelled(cancelled) => {
                let (scope, result) = *cancelled;
                match result {
                    Ok(mail::Cancelled::TakenBack(taken)) => {
                        // The words the user wrote, back where they can be
                        // edited — the entire point of the grace. Still a
                        // reply if it was one, so sending it again marks
                        // what it answers.
                        self.say(fl!("send-taken-back"));
                        return self.open_composer(Composer::new(
                            scope,
                            taken.draft,
                            taken.answering,
                        ));
                    }
                    Ok(mail::Cancelled::Sending) => self.say(fl!("send-being-sent")),
                    Ok(mail::Cancelled::Gone) => self.say(fl!("send-already-gone")),
                    Err(why) => self.say(why),
                }
                self.reload_outbox()
            }
            Message::DrainDue => Self::drain_due_now(),
            Message::OutboxesDrained(drained) => {
                // Failures are logged, not said: an account that is offline
                // fails on every poll, and its queued message says why in the
                // outbox list. A send given up on needs the user.
                for (account, why) in &drained.failures {
                    tracing::warn!(account, why, "could not send what was due");
                }
                let stopped = stopped_lines(&drained.stopped);
                if !stopped.is_empty() {
                    self.say(stopped.join(" "));
                } else if drained.sent > 0 {
                    self.say(fl!("sync-sent", count = drained.sent));
                }
                Task::batch([self.reload_outbox(), self.reload_conversations()])
            }
            Message::SendDelayChanged(text) => {
                if let Ok(seconds) = text.trim().parse::<u32>() {
                    self.remember(|config| config.send_delay_seconds = seconds);
                }
                self.send_delay = text;
                Task::none()
            }
            Message::SnoozeWoken(result) => match *result {
                Ok(0) => Task::none(),
                Ok(count) => {
                    self.say(fl!("snoozed-back", count = count));
                    // The messages are back in INBOX on the server; the next
                    // pull files them locally. Ask for one now rather than
                    // waiting out the poll.
                    self.sync_now()
                }
                Err(why) => {
                    self.say(fl!("snooze-failed", reason = why));
                    Task::none()
                }
            },

            Message::FolderDialogOpened(dialog) => {
                // One overlay at a time; a picker under a palette is neither.
                self.palette = None;
                self.palette_rows.clear();
                self.folder_dialog = Some(dialog);
                self.folder_dialog_window = self.routed;
                self.refresh_move_rows();
                cosmic::widget::text_input::focus(crate::ui::FOLDER_NAME_ID.clone())
            }
            Message::FolderNameChanged(name) => {
                if let Some(
                    FolderDialog::Create { name: field } | FolderDialog::Rename { name: field },
                ) = self.folder_dialog.as_mut()
                {
                    *field = name;
                }
                Task::none()
            }
            Message::MoveQueryChanged(query) => {
                if let Some(FolderDialog::Move {
                    query: field,
                    selected,
                }) = self.folder_dialog.as_mut()
                {
                    *field = query;
                    // The list under the cursor just changed.
                    *selected = 0;
                }
                self.refresh_move_rows();
                Task::none()
            }
            Message::MovePicked(index) => {
                self.folder_dialog = None;
                self.move_rows.clear();
                match self.folders.get(index).cloned() {
                    Some(destination) => self.move_conversation_to(destination),
                    None => Task::none(),
                }
            }
            Message::FolderDialogCancelled => {
                self.folder_dialog = None;
                self.move_rows.clear();
                Task::none()
            }
            Message::FolderDialogConfirmed => self.confirm_folder_dialog(),
            Message::FolderOpFinished(result) => match *result {
                Ok(status) => {
                    self.say(status);
                    // The folder list is the server's; the sync is what makes
                    // the change visible.
                    self.sync_now()
                }
                Err(why) => {
                    self.say(why);
                    Task::none()
                }
            },

            Message::DraftOpened(id) => self.open_draft(&id),
            Message::ForeignDraftOpened(uid) => self.open_foreign_draft(uid),
            Message::DraftDeleted(id) => {
                let Some(name) = self
                    .drafts
                    .iter()
                    .find(|draft| draft.id == id)
                    .map(|draft| {
                        if draft.subject.trim().is_empty() {
                            fl!("draft-no-subject")
                        } else {
                            draft.subject.clone()
                        }
                    })
                else {
                    return Task::none();
                };
                self.update(Message::FolderDialogOpened(FolderDialog::DeleteDraft {
                    id,
                    name,
                }))
            }
            Message::ComposeSend => self.send_draft(),
            Message::ComposeSent(sent) => self.composer_finished(*sent),
        }
    }

    fn account(&self) -> Option<&Account> {
        let id = self.selected_account.as_deref()?;
        self.accounts.iter().find(|a| a.id == id)
    }

    fn current_folder(&self) -> Option<&Folder> {
        self.folders.get(self.selected_folder?)
    }

    /// The folder to open when there is no reason to prefer another.
    fn default_folder(&self) -> Option<usize> {
        self.folders
            .iter()
            .position(|f| f.special_use == Some(SpecialUse::Inbox))
            .or(if self.folders.is_empty() {
                None
            } else {
                Some(0)
            })
    }

    fn rebuild_connection(&mut self) {
        self.connection = None;
        self.status = None;
        let Some(account) = self.account().cloned() else {
            return;
        };
        let store = match AccountStore::open_default() {
            Ok(store) => store,
            Err(why) => {
                self.say(why.to_string());
                return;
            }
        };
        match Connection::for_account(&store, &account) {
            Ok(Some(connection)) => {
                self.refresh_scopes(&connection, None);
                self.connection = Some(connection);
            }
            Ok(None) => self.say(fl!("no-mail-account")),
            Err(why) => self.say(why),
        }
    }

    fn clear_mailbox_state(&mut self) {
        self.folders.clear();
        self.selected_folder = None;
        self.conversations.clear();
        self.selected_conversation = None;
        self.opened = None;
        self.unread.clear();
        self.list_error = None;
        self.reader_error = None;
    }

    /// Reads the folders that already have a maildir on disk.
    ///
    /// A maildir is not enough on its own to reconstruct a folder's wire name
    /// and hierarchy, so this is only ever a starting point — the authoritative
    /// list arrives with the next sync. It exists so the window is not empty
    /// while a server is being waited on.
    fn load_cached_folders(&mut self) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            return Task::none();
        };
        let root = connection.root.join(&connection.account_id);
        let Ok(entries) = std::fs::read_dir(&root) else {
            return Task::none();
        };

        let mut folders: Vec<Folder> = entries
            .flatten()
            .filter(|entry| entry.path().join("cur").is_dir())
            .filter_map(|entry| {
                let local = entry.file_name().to_string_lossy().into_owned();
                let wire = unescape_local_name(&local)?;
                Some(cosmic_pim_mail::folder::from_list_entry(
                    &wire,
                    Some('/'),
                    &[],
                ))
            })
            .collect();
        cosmic_pim_mail::folder::sort_for_display(&mut folders);

        self.folders = folders;
        self.selected_folder = self.restore_folder();
        Task::batch([
            self.reload_conversations(),
            self.update_title(),
            // Which drafts are another device's is read from the Drafts
            // folder, which the first reload ran before it was known.
            self.reload_drafts(),
        ])
    }

    fn reload_conversations(&mut self) -> Task<Message> {
        let (Some(connection), Some(folder)) =
            (self.connection.clone(), self.current_folder().cloned())
        else {
            self.conversations.clear();
            return Task::none();
        };
        self.loading_conversations = true;
        cosmic::task::future(async move {
            let result =
                tokio::task::spawn_blocking(move || mail::conversations(&connection, &folder))
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
            Message::ConversationsLoaded(result)
        })
    }

    fn open_selected(&mut self) -> Task<Message> {
        let (Some(connection), Some(folder), Some(uid)) = (
            self.connection.clone(),
            self.current_folder().cloned(),
            self.selected_uid(),
        ) else {
            return Task::none();
        };
        // A message in the Drafts folder is unfinished writing, and opening it
        // means resuming it — in the composer, not the reader. This is also
        // how a draft written on another device becomes editable here.
        if folder.special_use == Some(SpecialUse::Drafts) {
            let Some(scope) = self.main_scope() else {
                return Task::none();
            };
            return cosmic::task::future(async move {
                let result = tokio::task::spawn_blocking(move || {
                    mail::edit_server_draft(&connection, &folder, uid)
                })
                .await
                .unwrap_or_else(|why| Err(why.to_string()));
                Message::ServerDraftOpened(Box::new((scope, result)))
            });
        }
        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || mail::open(&connection, &folder, uid))
                .await
                .unwrap_or_else(|why| Err(why.to_string()));
            Message::MessageOpened(Box::new(result))
        })
    }

    /// Mirrors draft edits and discards to the server, when there are any.
    ///
    /// Cheap to call optimistically: with nothing dirty and no tombstones the
    /// worker returns without opening a connection.
    fn sweep_drafts_now(&self) -> Task<Message> {
        match self.main_scope() {
            Some(scope) => Self::sweep_drafts_of(scope),
            None => Task::none(),
        }
    }

    /// [`Self::sweep_drafts_now`] for any account — a composer's, whichever
    /// account the sidebar shows.
    fn sweep_drafts_of(scope: Scope) -> Task<Message> {
        let Scope {
            connection,
            folders,
        } = scope;
        cosmic::task::future(async move {
            let result =
                tokio::task::spawn_blocking(move || mail::sweep_drafts(&connection, &folders))
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
            Message::DraftsSwept(Box::new(result))
        })
    }

    /// The message the reader is showing: the newest in the selected
    /// conversation.
    fn selected_uid(&self) -> Option<u32> {
        self.conversations
            .get(self.selected_conversation?)?
            .newest_uid()
    }

    fn sync_now(&mut self) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            self.say(fl!("no-mail-account"));
            return Task::none();
        };
        if self.syncing {
            return Task::none();
        }
        self.syncing = true;
        self.status = None;
        self.cycle += 1;
        let cycle = self.cycle;

        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || mail::sync(&connection, cycle))
                .await
                .unwrap_or_else(|why| Err(why.to_string()));
            Message::SyncFinished(Box::new(result))
        })
    }

    /// Sends what is due in every account's outbox, on the worker.
    ///
    /// Reads only the outboxes when nothing is due, which is the common case
    /// on a poll.
    fn drain_due_now() -> Task<Message> {
        cosmic::task::future(async move {
            let drained = tokio::task::spawn_blocking(|| {
                let now = chrono::Utc::now().timestamp_millis();
                match mail::due_connections(now) {
                    Ok(connections) => mail::drain_due(&connections, now),
                    Err(why) => mail::Drained {
                        failures: vec![(String::new(), why)],
                        ..mail::Drained::default()
                    },
                }
            })
            .await
            .unwrap_or_else(|why| mail::Drained {
                failures: vec![(String::new(), why.to_string())],
                ..mail::Drained::default()
            });
            Message::OutboxesDrained(Box::new(drained))
        })
    }

    /// Applies a flag change to the message the action was about.
    fn set_flags(&mut self, edit: impl Fn(Flags) -> Flags + Send + 'static) -> Task<Message> {
        let Some((connection, folder, uid)) = self
            .target()
            .map(|target| (target.connection.clone(), target.folder.clone(), target.uid))
        else {
            return Task::none();
        };

        // Reflected immediately so the button does not sit in the old state
        // waiting for a disk write; the reload that follows is what makes it
        // true rather than merely displayed.
        if let Some(opened) = self.opened_mut() {
            opened.flags = edit(opened.flags);
        }

        let description = fl!("undo-flags");
        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || {
                mail::set_flags(&connection, &folder, &[uid], edit).map(|previous| {
                    (!previous.is_empty()).then_some(UndoEntry {
                        description,
                        reverse: Reverse::Flags { folder, previous },
                        connection,
                    })
                })
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()));
            Message::Mutated(Box::new(result))
        })
    }

    /// Moves the whole selected conversation to a special-use folder.
    ///
    /// The whole conversation, not the one message the reader is showing:
    /// "archive" means the exchange is finished with, and leaving four of its
    /// six messages in the inbox is not what anybody meant.
    fn move_selected(&mut self, role: SpecialUse) -> Task<Message> {
        // The message's own account's Archive or Trash: a reader window
        // outlives the sidebar's account, and the selected account's folder
        // of that name is a folder of somebody else's mailbox.
        let Some(target) = self.target() else {
            return Task::none();
        };
        let Some(destination) = mail::special(target.folders, role).cloned() else {
            self.say(fl!("no-archive-folder"));
            return Task::none();
        };
        self.move_conversation_to(destination)
    }

    /// Snoozes the selected conversation until `until_ms`, with undo — a
    /// snooze is a move underneath, and regrettable in the same window.
    fn snooze_selected(&mut self, until_ms: i64) -> Task<Message> {
        let (Some(connection), Some(folder), Some(index)) = (
            self.connection.clone(),
            self.current_folder().cloned(),
            self.selected_conversation,
        ) else {
            return Task::none();
        };
        let Some(uids) = self.conversations.get(index).map(|c| c.uids.clone()) else {
            return Task::none();
        };
        self.opened = None;
        self.selected_conversation = None;

        let description = fl!("undo-snooze");
        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || {
                mail::snooze(&connection, &folder, &uids, until_ms).map(|messages| {
                    (!messages.is_empty()).then_some(UndoEntry {
                        description,
                        reverse: Reverse::Unmove { folder, messages },
                        connection,
                    })
                })
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()));
            Message::Mutated(Box::new(result))
        })
    }

    /// Wakes due snoozes, on the worker — skipping the connection entirely
    /// when the schedule has nothing due, which is the two-minute common case.
    fn wake_snoozed_now(&self) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || {
                let now = chrono::Utc::now().timestamp_millis();
                if !mail::has_due_snoozes(&connection, now) {
                    return Ok(0);
                }
                mail::wake_snoozed(&connection, now)
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()));
            Message::SnoozeWoken(Box::new(result))
        })
    }

    /// Moves the selected conversation to `destination`, with undo.
    fn move_conversation_to(&mut self, destination: Folder) -> Task<Message> {
        let Some((connection, folder, uids)) = self.target().map(|target| {
            (
                target.connection.clone(),
                target.folder.clone(),
                target.uids.to_vec(),
            )
        }) else {
            return Task::none();
        };
        if destination.wire_name == folder.wire_name {
            return Task::none();
        }

        // Filed, so whatever was showing it has nothing left to show: the
        // window if it came from one, the reading pane otherwise.
        let emptied = match self.detached_read() {
            Some(id) => self.drop_window(id),
            None => {
                self.opened = None;
                self.selected_conversation = None;
                Task::none()
            }
        };

        let description = fl!("undo-move", folder = destination.display_name.clone());
        let moved = cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || {
                mail::move_to(&connection, &folder, &destination, &uids).map(|messages| {
                    (!messages.is_empty()).then_some(UndoEntry {
                        description,
                        reverse: Reverse::Unmove { folder, messages },
                        connection,
                    })
                })
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()));
            Message::Mutated(Box::new(result))
        });
        Task::batch([emptied, moved])
    }

    /// Acts on what a launch asked for, whether it started this process or
    /// arrived over D-Bus at one already running.
    fn launch(&mut self, launch: Option<&crate::flags::Launch>) -> Task<Message> {
        match launch {
            Some(crate::flags::Launch::Mailto(url)) => {
                let url = url.clone();
                self.open_mailto(&url)
            }
            Some(crate::flags::Launch::Compose) => self.act(Action::Compose),
            None => Task::none(),
        }
    }

    /// The composer this message is about.
    ///
    /// Which is to say: the one belonging to the window the message came from.
    /// A composer only exists in a window of its own, so a message that
    /// arrived without a window — a menu entry pressed in the main window, a
    /// task nobody routed — is not about a composer at all, and says so.
    fn composer(&self) -> Option<&Composer> {
        match self.windows.get(&self.routed?) {
            Some(Detached::Compose(composer)) => Some(composer.as_ref()),
            _ => None,
        }
    }

    fn composer_mut(&mut self) -> Option<&mut Composer> {
        match self.windows.get_mut(&self.routed?) {
            Some(Detached::Compose(composer)) => Some(composer.as_mut()),
            _ => None,
        }
    }

    /// The selected account, as a window opened from the main one inherits it.
    fn main_scope(&self) -> Option<Scope> {
        Some(Scope {
            connection: self.connection.clone()?,
            folders: self.folders.clone(),
        })
    }

    /// The account the message being dispatched acts through: the window's
    /// own when it came from one, the selected account's otherwise.
    fn acting_scope(&self) -> Option<Scope> {
        match self.routed.and_then(|id| self.windows.get(&id)) {
            Some(detached) => Some(detached.scope().clone()),
            None => self.main_scope(),
        }
    }

    /// Brings every window of `connection`'s account up to date with it.
    ///
    /// The connection is rebuilt when the account is edited — a new password,
    /// a new server — and a window still holding the old one would send
    /// through a server the user has just moved away from. `folders` is the
    /// account's newly synced folder list, when there is one.
    fn refresh_scopes(&mut self, connection: &Connection, folders: Option<&[Folder]>) {
        for detached in self.windows.values_mut() {
            let scope = detached.scope_mut();
            if scope.connection.account_id != connection.account_id {
                continue;
            }
            scope.connection = connection.clone();
            if let Some(folders) = folders {
                scope.folders = folders.to_vec();
            }
            if let Detached::Compose(composer) = detached {
                composer.identity_labels = identity_labels(connection);
            }
        }
    }

    /// Is there an address to send from?
    ///
    /// The reply buttons are drawn either way, greyed rather than hidden: a
    /// missing button reads as a missing feature.
    fn can_send(connection: Option<&Connection>) -> bool {
        connection.is_some_and(|connection| connection.submission.is_some())
    }

    /// Which of its account's identities a composer is writing as, as an
    /// index into the dropdown's labels.
    fn identity_index(composer: &Composer) -> usize {
        composer
            .scope
            .connection
            .identities
            .iter()
            .position(|identity| {
                identity
                    .address
                    .eq_ignore_ascii_case(&composer.draft.from.address)
            })
            .unwrap_or(0)
    }

    /// Which window an action is being invoked from.
    fn surface(&self) -> actions::Surface {
        match self.routed.and_then(|id| self.windows.get(&id)) {
            Some(Detached::Compose(_)) => actions::Surface::Writing,
            Some(Detached::Read(_)) => actions::Surface::Reading,
            None => actions::Surface::Main,
        }
    }

    /// Which window a keystroke the framework swallowed was aimed at.
    ///
    /// Every message this application routes carries its window, so this is
    /// only for the hooks that do not: `on_escape` is a key libcosmic matched
    /// before this saw it, and the window it was meant for is the focused one.
    /// Deliberately not consulted by anything that arrives already routed —
    /// focus is a second answer to a question that already has one, and two
    /// answers is how they come to disagree.
    fn focused_detached(&self) -> Option<window::Id> {
        let id = self.core.focused_window()?;
        self.windows.contains_key(&id).then_some(id)
    }

    /// What a reader action is acting on: the message in the window the action
    /// came from, or the one in the reading pane.
    fn target(&self) -> Option<Target<'_>> {
        if let Some(id) = self.routed
            && let Some(Detached::Read(reading)) = self.windows.get(&id)
        {
            return Some(Target {
                connection: &reading.scope.connection,
                folders: &reading.scope.folders,
                folder: &reading.folder,
                uids: &reading.uids,
                uid: reading.opened.uid,
                opened: Some(&reading.opened),
            });
        }
        let conversation = self.conversations.get(self.selected_conversation?)?;
        Some(Target {
            connection: self.connection.as_ref()?,
            folders: &self.folders,
            folder: self.current_folder()?,
            uids: &conversation.uids,
            uid: conversation.newest_uid()?,
            opened: self.opened.as_ref(),
        })
    }

    /// The window this message came from, when it is one showing a message.
    fn detached_read(&self) -> Option<window::Id> {
        let id = self.routed?;
        matches!(self.windows.get(&id), Some(Detached::Read(_))).then_some(id)
    }

    /// The open message, wherever it is open, for the changes that are
    /// reflected before the disk agrees.
    fn opened_mut(&mut self) -> Option<&mut Opened> {
        if let Some(id) = self.routed
            && let Some(Detached::Read(reading)) = self.windows.get_mut(&id)
        {
            return Some(&mut reading.opened);
        }
        self.opened.as_mut()
    }

    /// The quoted-run state of whichever reader a message came from.
    fn expanded_quotes_mut(&mut self) -> &mut std::collections::HashSet<usize> {
        if let Some(id) = self.routed
            && let Some(Detached::Read(reading)) = self.windows.get_mut(&id)
        {
            return &mut reading.expanded_quotes;
        }
        &mut self.expanded_quotes
    }

    /// The open folder dialog, for whichever window `folder_dialog_window`
    /// names to draw.
    fn folder_dialog_view(&self) -> Option<Element<'_, Message>> {
        match self.folder_dialog.as_ref()? {
            FolderDialog::Create { name } => Some(crate::ui::folders::name_dialog(
                fl!("new-folder"),
                fl!("create"),
                name,
            )),
            FolderDialog::Rename { name } => Some(crate::ui::folders::name_dialog(
                fl!("rename-folder"),
                fl!("rename"),
                name,
            )),
            FolderDialog::Delete => self.current_folder().map(crate::ui::folders::delete_dialog),
            FolderDialog::RemoveAccount { name, queued, .. } => {
                let mut warning = fl!("remove-account-warning");
                if *queued > 0 {
                    warning.push(' ');
                    let queued: usize = *queued;
                    warning.push_str(&fl!("remove-account-queued", count = queued));
                }
                Some(crate::ui::folders::confirm_dialog(
                    fl!("remove-account-title", name = name.clone()),
                    warning,
                    fl!("remove"),
                ))
            }
            FolderDialog::DeleteRule { name, .. } => Some(crate::ui::folders::confirm_dialog(
                fl!("delete-rule-title", name = name.clone()),
                fl!("delete-rule-warning"),
                fl!("delete"),
            )),
            FolderDialog::DiscardQueued { name, .. } => Some(crate::ui::folders::confirm_dialog(
                fl!("discard-queued-title", name = name.clone()),
                fl!("discard-queued-warning"),
                fl!("discard"),
            )),
            FolderDialog::DeleteDraft { name, .. } => Some(crate::ui::folders::confirm_dialog(
                fl!("delete-draft-title", name = name.clone()),
                fl!("delete-draft-warning"),
                fl!("delete"),
            )),
            FolderDialog::Snooze => Some(crate::ui::folders::snooze_dialog()),
            FolderDialog::Label { query, selected } => Some(
                crate::ui::folders::LabelPicker {
                    query,
                    rows: &self.label_rows,
                    selected: *selected,
                }
                .view(),
            ),
            FolderDialog::SendLater => Some(crate::ui::folders::send_later_dialog()),
            FolderDialog::Move { query, selected } => Some(
                crate::ui::folders::MovePicker {
                    query,
                    matches: &self.move_rows,
                    folders: &self.folders,
                    selected: *selected,
                }
                .view(),
            ),
        }
    }

    /// Opens a window, with the chrome a window of our own drawing needs.
    ///
    /// Undecorated on purpose: `view_window` draws a COSMIC header bar into
    /// it, the same one the main window gets from the framework's template.
    /// The template itself is not available here — libcosmic applies it to the
    /// main window only — so the window's frame is this application's job.
    fn open_window(&mut self, detached: Detached, title: String) -> Task<Message> {
        let size = match &detached {
            // Wide enough for a quoted reply not to wrap at every line, tall
            // enough to see the fields and the first paragraph at once.
            Detached::Compose(_) => cosmic::iced::Size::new(760.0, 640.0),
            Detached::Read(_) => cosmic::iced::Size::new(820.0, 720.0),
        };
        let mut settings = window::Settings {
            size,
            min_size: Some(cosmic::iced::Size::new(400.0, 320.0)),
            resizable: true,
            resize_border: 8,
            decorations: false,
            transparent: true,
            // The close goes through `WindowCloseRequested` first, because a
            // composer has a draft to save before its window is allowed to
            // stop existing.
            exit_on_close_request: false,
            ..Default::default()
        };
        // The same app id the main window gets from the framework. Without it
        // a composer is a second application to the desktop: its own dock
        // entry, a fallback icon, and no grouping with the mail it came from.
        #[cfg(target_os = "linux")]
        {
            settings.platform_specific.application_id = Self::APP_ID.to_string();
        }
        let (id, opening) = window::open(settings);
        self.windows.insert(id, detached);
        Task::batch([
            opening.map(|id| cosmic::Action::App(Message::WindowOpened(id))),
            self.set_window_title(title, id),
        ])
    }

    /// Opens a composer in a window of its own.
    fn open_composer(&mut self, composer: Composer) -> Task<Message> {
        let title = compose_title(&composer.draft.subject);
        // Read again for each composer, so a contact added in Circle since
        // the last one is there to complete.
        Task::batch([
            self.open_window(Detached::Compose(Box::new(composer)), title),
            load_address_book(),
        ])
    }

    /// Puts the open message in a window of its own, and gives the reading
    /// pane back to the list.
    ///
    /// Moves rather than copies: the same message in two places is two places
    /// to press Archive, and the point of detaching is that the list can move
    /// on while this one stays put.
    fn detach_opened(&mut self) -> Task<Message> {
        // Already in a window of its own. Asking again means the user wants to
        // see it, so raise it rather than opening a second copy.
        if self.routed.is_some() {
            // Already in a window of its own, or in a composer, which has no
            // message to detach. Asking again means the user wants to see it,
            // so raise it rather than opening a second copy of the same
            // message.
            return match self.detached_read() {
                Some(id) => window::gain_focus(id),
                None => Task::none(),
            };
        }
        let (Some(folder), Some(index)) =
            (self.current_folder().cloned(), self.selected_conversation)
        else {
            return Task::none();
        };
        let Some(uids) = self.conversations.get(index).map(|c| c.uids.clone()) else {
            return Task::none();
        };
        let Some(scope) = self.main_scope() else {
            return Task::none();
        };
        let Some(opened) = self.opened.take() else {
            return Task::none();
        };
        let expanded_quotes = std::mem::take(&mut self.expanded_quotes);
        let title = read_title(&opened.message.subject);
        self.open_window(
            Detached::Read(Box::new(Reading {
                scope,
                folder,
                uids,
                opened,
                expanded_quotes,
            })),
            title,
        )
    }

    /// A window is closing: keep whatever it was holding, then let it go.
    ///
    /// The draft save is the reason this exists. A composer closed by its own
    /// header bar and one closed by the compositor have to lose the same
    /// amount of writing, which is none.
    fn close_window(&mut self, id: window::Id) -> Task<Message> {
        let previous = self.routed.replace(id);
        let saved = self.save_composer(true);
        self.routed = previous;
        Task::batch([saved, self.drop_window(id)])
    }

    /// Saves every open composer, for the moment the process is about to stop
    /// existing and there is no later.
    ///
    /// Synchronous, like the single-composer path it replaces: a `Task`
    /// returned at exit races the exit and loses.
    fn save_open_drafts(&mut self) {
        for detached in self.windows.values_mut() {
            let Detached::Compose(composer) = detached else {
                continue;
            };
            if !composer.is_worth_saving() {
                continue;
            }
            // The id is kept, not discarded, and that is the whole
            // correctness of this loop. Quitting through the application
            // rather than the window runs `on_app_exit` *and then* closes the
            // main window, which arrives back here as `WindowsClosing` — so
            // this saves twice. A composer that has never been saved carries
            // no id, `save_draft` mints one from the clock, and a second pass
            // a few milliseconds later would mint a different one: two draft
            // files for one half-written message, and the mirror would then
            // put both on the server. Writing the id back makes the second
            // pass a replacement, which is what `Drafts::save` is built for.
            //
            // Each into its own account's drafts, whichever is selected.
            match mail::save_draft(
                &composer.scope.connection,
                composer.draft_id.as_deref(),
                &composer.resolved(),
            ) {
                Ok(id) => composer.draft_id = Some(id),
                Err(why) => tracing::error!(%why, "a draft was lost on exit"),
            }
        }
    }

    /// Opens a composer on a `mailto:` link, in a window of its own.
    fn open_mailto(&mut self, url: &str) -> Task<Message> {
        // From the window that followed the link — an unsubscribe in a
        // detached message goes from that message's account.
        let Some((scope, identity)) = self.acting_scope().and_then(|scope| {
            let identity = scope.connection.submission.as_ref()?.identity.clone();
            Some((scope, identity))
        }) else {
            self.say(fl!("no-from-address"));
            self.context_page = ContextPage::Accounts;
            self.core.set_show_context(true);
            return Task::none();
        };
        if let Some(draft) = crate::mailto::prefill(url, identity) {
            return self.open_composer(Composer::new(scope, draft, None));
        }
        Task::none()
    }

    /// Opens the composer with a draft built from the current state.
    fn compose(
        &mut self,
        match_recipient: bool,
        build: impl FnOnce(Option<&Opened>, cosmic_pim_mail::Mailbox) -> cosmic_pim_mail::Draft,
    ) -> Task<Message> {
        // The account of the window that asked: a reply from a detached
        // message is written from the account that message is in.
        let Some((scope, mut identity)) = self.acting_scope().and_then(|scope| {
            let identity = scope.connection.submission.as_ref()?.identity.clone();
            Some((scope, identity))
        }) else {
            // Not a silent no-op: without a From address there is nothing to
            // send as, and the user needs to be told where to fix it.
            self.say(fl!("no-from-address"));
            self.context_page = ContextPage::Accounts;
            self.core.set_show_context(true);
            return Task::none();
        };

        // Whichever reader asked — the pane, or the window the Reply button
        // was pressed in. A reply opened from a detached message answers that
        // message, however far the list has moved on since.
        let target = self.target();
        let opened = target.as_ref().and_then(|target| target.opened);

        // A reply goes out as the identity the original was addressed to —
        // answering mail sent to an alias from the primary address outs the
        // alias. A fresh compose stays on the primary, whatever is open.
        if match_recipient
            && let Some(opened) = opened
            && let Some(matched) =
                opened
                    .message
                    .to
                    .iter()
                    .chain(&opened.message.cc)
                    .find_map(|recipient| {
                        scope
                            .connection
                            .identities
                            .iter()
                            .find(|m| m.address.eq_ignore_ascii_case(&recipient.address))
                    })
        {
            identity = matched.clone();
        }

        // A reply marks the message it answers — but only once it is actually
        // away, so a cancelled reply leaves no trace.
        let answering = target.as_ref().and_then(|target| {
            target
                .opened
                .map(|opened| mail::answers_for(target.folder, opened))
        });

        let draft = build(opened, identity);
        self.open_composer(Composer::new(scope, draft, answering))
    }

    /// Keeps what the current window's composer was holding, unless told not
    /// to.
    ///
    /// Keeping is the default because the cost of the two mistakes is not
    /// symmetric: a stray draft is a line in a list, and a discarded one is
    /// gone. Discarding is a separate button that says what it does.
    ///
    /// The window itself is somebody else's business — this is called both by
    /// the composer's own buttons and by a window closing under it, and only
    /// one of those has a window left to close afterwards.
    fn save_composer(&mut self, keep: bool) -> Task<Message> {
        let Some(composer) = self.composer() else {
            return Task::none();
        };
        // Its own account's drafts, not the selected account's.
        let scope = composer.scope.clone();
        let connection = scope.connection.clone();
        let draft_id = composer.draft_id.clone();
        let resolved = composer.is_worth_saving().then(|| composer.resolved());

        if !keep {
            if let Some(id) = draft_id.as_deref()
                && let Err(why) = mail::delete_draft(&connection, id)
            {
                self.say(why);
            }
            // The discard left a tombstone if the draft was mirrored; the
            // sweep retires the server copy now rather than at the next poll.
            return Task::batch([self.reload_drafts(), Self::sweep_drafts_of(scope)]);
        }

        let Some(resolved) = resolved else {
            return Task::none();
        };
        match mail::save_draft(&connection, draft_id.as_deref(), &resolved) {
            Ok(_) => Task::batch([self.reload_drafts(), Self::sweep_drafts_of(scope)]),
            Err(why) => {
                // The window is going, so this cannot be shown beside the text
                // it lost. Saying so in a toast is the least bad thing
                // available, and it is why saving is also possible without
                // closing.
                self.say(fl!("draft-not-saved", reason = why));
                Task::none()
            }
        }
    }

    /// The composer's own Save-draft and Discard buttons: deal with the
    /// writing, then close the window it was in.
    fn finish_composing(&mut self, keep: bool) -> Task<Message> {
        let Some(id) = self.routed else {
            return Task::none();
        };
        let saved = self.save_composer(keep);
        Task::batch([saved, self.drop_window(id)])
    }

    /// The message is away: the window has nothing left to hold.
    fn discard_composer(&mut self) -> Task<Message> {
        match self.routed {
            Some(id) => self.drop_window(id),
            None => Task::none(),
        }
    }

    /// Lets go of a window — what it was holding, and the window itself.
    fn drop_window(&mut self, id: window::Id) -> Task<Message> {
        self.windows.remove(&id);
        self.maximized.remove(&id);
        self.forget_window_dialog(id);
        window::close(id)
    }

    /// Closes the dialog a window opened, when that window goes. Nothing would
    /// draw it any more, and it would still take the next Escape.
    fn forget_window_dialog(&mut self, id: window::Id) {
        if self.folder_dialog_window == Some(id) {
            self.folder_dialog = None;
            self.folder_dialog_window = None;
        }
    }

    /// Leaves the open message's list, by the least ceremonious route it
    /// offers.
    fn unsubscribe(&mut self) -> Task<Message> {
        let Some(route) = self
            .target()
            .and_then(|target| target.opened)
            .and_then(|opened| mail::unsubscribe_route(&opened.message))
        else {
            return Task::none();
        };
        match route {
            mail::Unsubscribe::OneClick(url) => {
                self.say(fl!("unsubscribing"));
                cosmic::task::future(async move {
                    let result =
                        tokio::task::spawn_blocking(move || mail::unsubscribe_one_click(&url))
                            .await
                            .unwrap_or_else(|why| Err(why.to_string()));
                    Message::Unsubscribed(result)
                })
            }
            // Leaving the list is sending a message, and the composer already
            // knows how — the same mailto path a link would take.
            mail::Unsubscribe::Mailto(url) => self.open_mailto(&url),
            mail::Unsubscribe::Browser(url) => {
                if let Err(why) = open::that_detached(&url) {
                    self.say(why.to_string());
                }
                Task::none()
            }
        }
    }

    /// Reads the shared account list again if it changed on disk since it
    /// was last read — an account added in the Accounts window, or in Slate
    /// or Circle.
    ///
    /// The file's size and modification time decide, which is one `stat` per
    /// look. A list that cannot be read is not a list with nobody in it: what
    /// is on screen stays, and the file is read again when it next changes.
    fn accounts_file_check(&mut self) -> Task<Message> {
        let path = cosmic_pim_accounts::account::default_config_path();
        if !self.accounts_stamp.changed(&path) {
            return Task::none();
        }
        match AccountStore::open_default() {
            Ok(store) => self.accounts_reloaded(store.accounts().to_vec()),
            Err(why) => {
                tracing::warn!(%why, "could not re-read the shared account store");
                Task::none()
            }
        }
    }

    /// Takes a list of accounts read again from disk, and follows what
    /// happened to the account on screen.
    fn accounts_reloaded(&mut self, accounts: Vec<Account>) -> Task<Message> {
        let moved = reloaded(self.account(), &accounts);
        self.accounts = accounts;
        if self.mail_form.as_ref().is_some_and(|form| {
            !self
                .accounts
                .iter()
                .any(|account| account.id == form.account_id)
        }) {
            self.mail_form = None;
        }
        match moved {
            Reloaded::Kept => Task::none(),
            Reloaded::Edited => {
                // The connection carries the account as it was: its servers,
                // its login. The mailbox on screen is still this account's.
                self.watch_generation += 1;
                self.watching = false;
                self.rebuild_connection();
                if self.syncing || self.connection.is_none() {
                    return Task::none();
                }
                self.sync_now()
            }
            Reloaded::Elsewhere => self.leave_account(),
        }
    }

    /// The account on screen is not in the list: moves to the first one
    /// there is — which is the welcome page turning into an inbox, when there
    /// was none — or to nothing.
    fn leave_account(&mut self) -> Task<Message> {
        self.selected_account = None;
        self.watch_generation += 1;
        self.watching = false;
        self.undo_stack.clear();
        self.clear_mailbox_state();
        if let Some(next) = self.accounts.first().map(|account| account.id.clone()) {
            return self.update(Message::AccountSelected(next));
        }
        self.rebuild_connection();
        Task::none()
    }

    /// Writes one attachment of the open message out and opens it in its
    /// application. Offered only where [`mail::openable`] says so, and
    /// refused by [`mail::stage_attachment`] when the contents disagree.
    fn open_attachment(&mut self, index: usize) -> Task<Message> {
        let Some((connection, folder, uid)) = self
            .target()
            .map(|target| (target.connection.clone(), target.folder.clone(), target.uid))
        else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || {
                mail::stage_attachment(&connection, &folder, uid, index)
            })
            .await
            .unwrap_or_else(|why| Err(mail::NotOpened::Failed(why.to_string())));
            Message::AttachmentStaged(result)
        })
    }

    /// Saves one attachment of the open message.
    fn save_attachment(&mut self, index: usize) -> Task<Message> {
        let Some((connection, folder, uid)) = self
            .target()
            .map(|target| (target.connection.clone(), target.folder.clone(), target.uid))
        else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || {
                mail::save_attachment(&connection, &folder, uid, index)
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()));
            Message::AttachmentSaved(result)
        })
    }

    /// Writes the rules as shown back to disk, saying so if it fails.
    fn save_rules_now(&mut self) {
        if let Some(connection) = self.connection.as_ref()
            && let Err(why) = mail::save_rules(connection, &self.rules)
        {
            self.say(why);
        }
    }

    /// Loads the rules and rebuilds the move dropdown before the page shows.
    fn open_rules_page(&mut self) {
        if let Some(connection) = self.connection.as_ref() {
            match mail::load_rules(connection) {
                Ok(rules) => self.rules = rules,
                Err(why) => self.say(why),
            }
        }
        let movable: Vec<&Folder> = self.folders.iter().filter(|f| !f.no_select).collect();
        self.rule_move_labels = std::iter::once(fl!("rule-move-none"))
            .chain(movable.iter().map(|f| f.display_name.clone()))
            .collect();
        self.rule_move_wires = movable.iter().map(|f| f.wire_name.clone()).collect();
    }

    /// Runs the rules over newly arrived mail, on the worker.
    fn apply_rules_now(&self) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            return Task::none();
        };
        let folders = self.folders.clone();
        cosmic::task::future(async move {
            let result =
                tokio::task::spawn_blocking(move || mail::apply_rules(&connection, &folders))
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
            Message::RulesApplied(Box::new(result))
        })
    }

    /// The selected folder, if renaming or deleting it is a thing that can be
    /// offered — with the reason in the status line when it cannot.
    ///
    /// Special-use folders are refused: INBOX cannot be deleted at all, and a
    /// deleted Trash or Sent breaks every verb that files into it. The server
    /// would refuse some of these anyway; refusing them all here means the
    /// refusal comes with words rather than a server error code.
    fn actionable_folder(&mut self) -> Option<Folder> {
        let Some(folder) = self.current_folder().cloned() else {
            self.say(fl!("no-folder-selected"));
            return None;
        };
        if folder.special_use.is_some() || folder.wire_name.eq_ignore_ascii_case("INBOX") {
            self.say(fl!("folder-is-special", name = folder.display_name));
            return None;
        }
        Some(folder)
    }

    /// Recomputes what the label picker shows for its current query.
    fn refresh_label_rows(&mut self) {
        let Some(FolderDialog::Label { query, .. }) = self.folder_dialog.as_ref() else {
            self.label_rows.clear();
            return;
        };
        let applied = self
            .selected_conversation
            .and_then(|index| self.conversation_labels.get(index))
            .cloned()
            .unwrap_or_default();
        self.label_rows = self
            .known_labels
            .iter()
            .filter(|name| actions::label_matches(query, name))
            .map(|name| {
                let on = applied
                    .iter()
                    .any(|carried| carried.eq_ignore_ascii_case(name));
                (name.clone(), on)
            })
            .collect();
    }

    /// Applies or clears one label on the selected conversation, with undo.
    fn set_label_on_selection(&mut self, name: String, on: bool) -> Task<Message> {
        let (Some(connection), Some(folder), Some(index)) = (
            self.connection.clone(),
            self.current_folder().cloned(),
            self.selected_conversation,
        ) else {
            return Task::none();
        };
        let Some(uids) = self.conversations.get(index).map(|c| c.uids.clone()) else {
            return Task::none();
        };
        let description = if on {
            fl!("undo-labelled", label = name.clone())
        } else {
            fl!("undo-unlabelled", label = name.clone())
        };
        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || {
                mail::set_label(&connection, &folder, &uids, &name, on).map(|previous| {
                    (!previous.is_empty()).then_some(UndoEntry {
                        description,
                        reverse: Reverse::Flags { folder, previous },
                        connection,
                    })
                })
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()));
            Message::Mutated(Box::new(result))
        })
    }

    /// Recomputes what the move picker shows for its current query.
    fn refresh_move_rows(&mut self) {
        let Some(FolderDialog::Move { query, .. }) = self.folder_dialog.as_ref() else {
            self.move_rows.clear();
            return;
        };
        let current = self.current_folder().map(|f| f.wire_name.clone());
        self.move_rows = self
            .folders
            .iter()
            .enumerate()
            .filter(|(_, folder)| {
                // Not the folder the message is in — moving there is staying —
                // and not a container the server refuses to SELECT.
                !folder.no_select
                    && Some(&folder.wire_name) != current.as_ref()
                    && actions::label_matches(query, &folder.display_name)
            })
            .map(|(index, _)| index)
            .collect();
    }

    /// The folder dialogs that act on this device only, confirmed.
    fn confirm_local_dialog(&mut self, dialog: &FolderDialog) -> Option<Task<Message>> {
        match dialog {
            FolderDialog::RemoveAccount { id, .. } => {
                let id = id.clone();
                Some(self.remove_account(&id))
            }
            FolderDialog::DeleteRule { index, .. } => {
                let index = *index;
                if index < self.rules.len() {
                    self.rules.remove(index);
                    self.save_rules_now();
                }
                Some(Task::none())
            }
            // Local: the outbox is a directory on this device.
            FolderDialog::DiscardQueued { id, .. } => {
                if let Some(connection) = self.connection.as_ref()
                    && let Err(why) = mail::discard_queued(connection, id)
                {
                    self.say(why);
                }
                Some(self.reload_outbox())
            }
            FolderDialog::DeleteDraft { id, .. } => {
                if let Some(connection) = self.connection.as_ref()
                    && let Err(why) = mail::delete_draft(connection, id)
                {
                    self.say(why);
                }
                // The delete left a tombstone if the draft was mirrored; the
                // sweep retires the server copy now.
                Some(Task::batch([self.reload_drafts(), self.sweep_drafts_now()]))
            }
            _ => None,
        }
    }

    /// Runs whichever folder dialog is open, on the worker.
    fn confirm_folder_dialog(&mut self) -> Task<Message> {
        let Some(dialog) = self.folder_dialog.take() else {
            return Task::none();
        };
        // Read before the rows are cleared: the picker's selection is an index
        // into them.
        let picked = if let FolderDialog::Move { selected, .. } = &dialog {
            self.move_rows.get(*selected).copied()
        } else {
            None
        };
        self.move_rows.clear();

        // Before the connection guard below: none of these touches a server,
        // and an account with no working mail endpoint is exactly the one a
        // user is most likely to be removing.
        if let Some(done) = self.confirm_local_dialog(&dialog) {
            return done;
        }

        let Some(connection) = self.connection.clone() else {
            return Task::none();
        };

        match dialog {
            FolderDialog::Create { name } => {
                let status = fl!("folder-created", name = name.clone());
                cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        mail::create_folder(&connection, &name).map(|()| status)
                    })
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
                    Message::FolderOpFinished(Box::new(result))
                })
            }
            FolderDialog::Rename { name } => {
                let Some(folder) = self.current_folder().cloned() else {
                    return Task::none();
                };
                let status = fl!("folder-renamed", name = name.clone());
                cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        mail::rename_folder(&connection, &folder, &name).map(|()| status)
                    })
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
                    Message::FolderOpFinished(Box::new(result))
                })
            }
            FolderDialog::Delete => {
                let Some(folder) = self.current_folder().cloned() else {
                    return Task::none();
                };
                // The view must not keep showing a mailbox that is going away.
                self.selected_folder = None;
                self.conversations.clear();
                self.selected_conversation = None;
                self.opened = None;
                let status = fl!("folder-deleted", name = folder.display_name.clone());
                cosmic::task::future(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        mail::delete_folder(&connection, &folder).map(|()| status)
                    })
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
                    Message::FolderOpFinished(Box::new(result))
                })
            }
            FolderDialog::Snooze | FolderDialog::SendLater => Task::none(),
            // Returned above, before the connection guard — none needs a
            // server.
            FolderDialog::RemoveAccount { .. }
            | FolderDialog::DeleteRule { .. }
            | FolderDialog::DiscardQueued { .. }
            | FolderDialog::DeleteDraft { .. } => Task::none(),
            FolderDialog::Label { query, selected } => {
                // Enter toggles the highlighted row; with no row and a typed
                // name, it creates the label and applies it.
                if let Some((name, on)) = self.label_rows.get(selected).cloned() {
                    // Reopen the dialog: labelling is often several labels.
                    self.folder_dialog = Some(FolderDialog::Label { query, selected });
                    self.refresh_label_rows();
                    return self.update(Message::LabelToggled(name, !on));
                }
                let name = query.trim().to_owned();
                if name.is_empty() {
                    return Task::none();
                }
                self.folder_dialog = Some(FolderDialog::Label {
                    query: String::new(),
                    selected: 0,
                });
                self.refresh_label_rows();
                self.update(Message::LabelToggled(name, true))
            }
            FolderDialog::Move { .. } => match picked.and_then(|i| self.folders.get(i)).cloned() {
                Some(destination) => self.move_conversation_to(destination),
                None => Task::none(),
            },
        }
    }

    /// Recomputes what the palette shows for its current query.
    fn refresh_palette_rows(&mut self) {
        let Some((query, _)) = self.palette.as_ref() else {
            self.palette_rows.clear();
            return;
        };
        let has_message = self.opened.is_some();
        self.palette_rows = actions::bindings()
            .into_iter()
            .filter(|binding| {
                // An action that needs a message, offered with none open, is a
                // row that does nothing — hidden rather than greyed, because a
                // palette is searched, not browsed.
                (has_message || !binding.action.needs_a_message())
                    && binding.action != Action::Palette
                    && actions::label_matches(query, &binding.action.label())
            })
            .map(|binding| {
                let shortcut = binding.shortcut();
                (binding.action, shortcut)
            })
            .collect();
    }

    /// Runs a browser sign-in on a worker thread.
    fn sign_in(&mut self, provider_id: &str) -> Task<Message> {
        if self.signing_in {
            return Task::none();
        }
        // The address is the add form's: the sign-in buttons live on it.
        let email = self
            .add_form
            .as_ref()
            .map(|form| form.email.trim().to_owned())
            .unwrap_or_default();
        if !email.contains('@') {
            return self.with_add_form(|form| form.error = Some(fl!("sign-in-needs-address")));
        }
        self.signing_in = true;
        self.say(fl!("sign-in-browser"));
        let provider_id = provider_id.to_owned();

        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || mail::sign_in(&provider_id, &email))
                .await
                .unwrap_or_else(|why| Err(why.to_string()));
            Message::SignInFinished(Box::new(result))
        })
    }

    /// Looks up the account's servers from its address.
    fn discover_settings(&mut self) -> Task<Message> {
        let Some(form) = self.mail_form.as_mut() else {
            return Task::none();
        };
        // The From address if it has one, else the account's username — which
        // for an account Slate created is often the address anyway.
        let email = if form.from_address.trim().is_empty() {
            form.account_username.clone()
        } else {
            form.from_address.trim().to_owned()
        };
        if form.discovering {
            return Task::none();
        }
        // The registry answers without a network and with more authority than
        // the probing stages have; only a miss goes on to them.
        if let Some(endpoint) = mail::provider_settings(&email) {
            form.apply_endpoint(&endpoint);
            return Task::none();
        }
        form.discovering = true;
        form.error = None;

        cosmic::task::future(async move {
            let found = tokio::task::spawn_blocking(move || mail::discover(&email))
                .await
                .unwrap_or_else(|why| Err(why.to_string()));
            Message::MailFormDiscovered(Box::new(found))
        })
    }

    /// Writes a setting through `cosmic-config`.
    ///
    /// Best-effort: a setting that could not be saved is worth a log line and
    /// nothing more. Refusing to change the selection because the disk is full
    /// would be making a small problem into the user's problem.
    fn remember(&mut self, edit: impl FnOnce(&mut Config)) {
        edit(&mut self.config);
        let Ok(context) = cosmic_config::Config::new(Self::APP_ID, Config::VERSION) else {
            return;
        };
        if let Err(why) = self.config.write_entry(&context) {
            tracing::warn!(%why, "could not save the settings");
        }
    }

    /// The folder to open when there is no reason to prefer another.
    ///
    /// The one that was open last, if the server still has it; otherwise the
    /// inbox. Remembering is what stops somebody who reads out of Archive from
    /// having to navigate there on every launch.
    fn restore_folder(&self) -> Option<usize> {
        // Not the server's Drafts folder: it has no row of its own any more —
        // the sidebar's one Drafts entry shows the drafts view — so restoring
        // it would list a folder nothing in the sidebar shows as selected.
        self.folders
            .iter()
            .position(|folder| {
                folder.wire_name == self.config.last_folder
                    && folder.special_use != Some(SpecialUse::Drafts)
            })
            .or_else(|| self.default_folder())
    }

    /// Puts the folder and the account in the window title.
    ///
    /// Which matters more here than in a single-document application: with two
    /// accounts open in two windows, "Envelope" twice in the switcher is not
    /// enough to tell them apart.
    fn update_title(&mut self) -> Task<Message> {
        let mut title = fl!("app-title");
        if let Some(folder) = self.current_folder() {
            title = format!("{} — {title}", folder.leaf_name());
        }
        if self.accounts.len() > 1
            && let Some(account) = self.account()
        {
            title = format!("{title} ({})", account.display_name);
        }
        match self.core.main_window_id() {
            Some(id) => self.set_window_title(title, id),
            None => Task::none(),
        }
    }

    /// Parks a watch on the inbox, if none is parked.
    ///
    /// Push mail: the server tells us, instead of the poll asking every two
    /// minutes. The poll stays — it is the fallback for servers without IDLE,
    /// and it is what drains the writeback queue on a schedule.
    fn start_watch(&mut self) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            return Task::none();
        };
        if self.watching {
            return Task::none();
        }
        self.watching = true;
        let generation = self.watch_generation;

        // Under IDLE's 29-minute ceiling, and short enough that a thread
        // orphaned by an account switch dies within minutes rather than
        // holding a connection for half an hour.
        const WATCH: std::time::Duration = std::time::Duration::from_mins(4);

        cosmic::task::future(async move {
            let outcome =
                tokio::task::spawn_blocking(move || mail::watch_inbox(&connection, WATCH))
                    .await
                    .unwrap_or_else(|why| Err(why.to_string()));
            Message::WatchEnded {
                generation,
                outcome,
            }
        })
    }

    fn watch_ended(
        &mut self,
        generation: u64,
        outcome: Result<mail::WatchOutcome, String>,
    ) -> Task<Message> {
        if generation != self.watch_generation {
            // A watch from before an account switch. Its news is about a
            // mailbox that is no longer showing.
            return Task::none();
        }
        self.watching = false;
        match outcome {
            Ok(mail::WatchOutcome::Changed) => {
                // The sync is what acts on the news; the watch restarts once
                // it has told us. Quiet, like the poll — push mail arriving is
                // not something to narrate.
                let sync = if self.syncing {
                    Task::none()
                } else {
                    self.sync_now()
                };
                Task::batch([sync, self.start_watch()])
            }
            Ok(mail::WatchOutcome::TimedOut) => self.start_watch(),
            Ok(mail::WatchOutcome::Unsupported) => {
                // The poll covers this account. Reconnecting forever to hear
                // the same no would be all cost.
                tracing::info!("the server has no IDLE; staying on the poll");
                Task::none()
            }
            Err(why) => {
                // The network dropped, or the server did. Wait out a beat
                // before reconnecting so a hard-down server is not hammered.
                tracing::debug!(why, "the inbox watch ended with an error; will retry");
                let generation = self.watch_generation;
                cosmic::task::future(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    Message::WatchEnded {
                        generation,
                        outcome: Ok(mail::WatchOutcome::TimedOut),
                    }
                })
            }
        }
    }

    /// Is something expecting characters?
    ///
    /// Single-letter shortcuts must not fire while a text field has focus —
    /// pressing `c` in the composer has to type a `c`. Modifier combinations
    /// are exempt, which is the whole reason they exist alongside the letters.
    ///
    /// Derived from what is on screen rather than counted from focus events,
    /// and that is the whole point. A field removed from the tree never sends
    /// the unfocus that would balance a count — the palette closing on Enter
    /// does exactly that — so a counter drifts up and never comes down, and
    /// every single-letter shortcut stays dead for the rest of the session
    /// with nothing to show why. The search box in the header is the one
    /// field that outlives every surface, so it is the one whose focus is
    /// worth tracking; everything else lives inside something this can see.
    /// The composer moved into a window of its own, so this is now a question
    /// about *which* window: `c` typed into a composer must be a `c`, and the
    /// same `c` typed into a detached message must still open a composer.
    fn typing(&self) -> bool {
        if self.composer().is_some() {
            return true;
        }
        // A detached message is a reader. It has no text fields, so the
        // single-letter shortcuts work there exactly as they do in the list —
        // and the main window's own state is not its business.
        if self.detached_read().is_some() {
            return false;
        }
        self.search_focused
            || self.palette.is_some()
            || self.folder_dialog.is_some()
            || self.core.show_context()
    }

    /// Decides what a key press meant.
    fn key_pressed(
        &mut self,
        modifiers: &cosmic::iced::keyboard::Modifiers,
        key: &cosmic::iced::keyboard::Key,
        physical: Option<&cosmic::iced::keyboard::key::Physical>,
    ) -> Task<Message> {
        // Combinations first, and whatever has focus: that is what a modifier
        // is for. Matched against the same map the menu draws its accelerators
        // from, so the two cannot drift.
        for (bind, action) in &self.key_binds {
            if bind.matches(*modifiers, key, physical) {
                let action = action.0;
                self.pending_chord = None;
                return self.act(action);
            }
        }

        // The move and label pickers' arrows, same mechanism as the
        // palette's below.
        let picker_rows = match self.folder_dialog.as_ref() {
            Some(FolderDialog::Label { .. }) => Some(self.label_rows.len()),
            Some(FolderDialog::Move { .. }) => Some(self.move_rows.len()),
            _ => None,
        };
        if let (
            Some(rows),
            Some(FolderDialog::Move { selected, .. } | FolderDialog::Label { selected, .. }),
        ) = (picker_rows, self.folder_dialog.as_mut())
        {
            use cosmic::iced::keyboard::key::Named;
            let last = rows.saturating_sub(1);
            match key {
                cosmic::iced::keyboard::Key::Named(Named::ArrowDown) => {
                    *selected = (*selected + 1).min(last);
                    return Task::none();
                }
                cosmic::iced::keyboard::Key::Named(Named::ArrowUp) => {
                    *selected = selected.saturating_sub(1);
                    return Task::none();
                }
                _ => {}
            }
        }

        // The palette's arrows, while it is open. Its input has focus, so
        // these arrive here only because a single-line input ignores vertical
        // arrows — which is exactly the gap that makes this work.
        if let Some((_, selected)) = self.palette.as_mut() {
            use cosmic::iced::keyboard::key::Named;
            let last = self.palette_rows.len().saturating_sub(1);
            match key {
                cosmic::iced::keyboard::Key::Named(Named::ArrowDown) => {
                    *selected = (*selected + 1).min(last);
                    return Task::none();
                }
                cosmic::iced::keyboard::Key::Named(Named::ArrowUp) => {
                    *selected = selected.saturating_sub(1);
                    return Task::none();
                }
                _ => {}
            }
        }

        if self.typing() {
            // A half-typed chord does not survive somebody clicking into a
            // field and typing; it would fire on whatever they pressed after.
            self.pending_chord = None;
            return Task::none();
        }

        if !bare(modifiers) {
            self.pending_chord = None;
            return Task::none();
        }

        let cosmic::iced::keyboard::Key::Character(text) = key else {
            self.pending_chord = None;
            return Task::none();
        };
        let Some(character) = text.chars().next().filter(|_| text.chars().count() == 1) else {
            self.pending_chord = None;
            return Task::none();
        };

        match actions::for_bare(character, self.pending_chord.take()) {
            Resolved::Act(action) => self.act(action),
            Resolved::Pending(first) => {
                self.pending_chord = Some(first);
                Task::none()
            }
            Resolved::Nothing => Task::none(),
        }
    }

    /// Performs one of the registry's actions.
    ///
    /// The single place an action becomes behaviour, so a keystroke, a menu
    /// entry, and a button cannot drift apart about what it does.
    fn act(&mut self, action: Action) -> Task<Message> {
        // A window of one's own only does what that window is for. Without
        // this, `e` typed into a message opened an hour ago would archive
        // whatever the list happens to have selected now.
        if !action.allowed_in(self.surface()) {
            return Task::none();
        }
        match action {
            Action::Compose => self.update(Message::Compose),
            Action::Reply => self.update(Message::Reply { all: false }),
            Action::ReplyAll => self.update(Message::Reply { all: true }),
            Action::Forward => self.update(Message::Forward),
            Action::Send => {
                if self.composer().is_some() {
                    self.update(Message::ComposeSend)
                } else {
                    Task::none()
                }
            }

            Action::Next => self.step_selection(1),
            Action::Previous => self.step_selection(-1),
            Action::Archive => self.update(Message::Archive),
            Action::Delete => self.update(Message::Delete),
            Action::ToggleRead => self.update(Message::ToggleRead),
            Action::ToggleFlagged => self.update(Message::ToggleFlagged),
            Action::Detach => self.update(Message::Detach),

            Action::ImportMbox => self.update(Message::ImportMbox),
            // Ctrl+Z means "take back what I just did", and inside the
            // composer what the user just did was type. Before this it reached
            // past the composer and un-archived a conversation they had
            // finished with — the same keystroke, two windows away from what
            // they were looking at.
            Action::Undo => {
                if self.composer_mut().is_some_and(Composer::undo) {
                    return Task::none();
                }
                self.undo()
            }
            Action::Redo => {
                if let Some(composer) = self.composer_mut() {
                    composer.redo();
                }
                Task::none()
            }
            Action::Search => {
                // Focus rather than a mode: the box is always there, and this
                // is the keystroke that puts the cursor in it.
                self.showing_drafts = false;
                self.showing_outbox = false;
                cosmic::widget::text_input::focus(SEARCH_ID.clone())
            }
            Action::Sync => self.update(Message::SyncNow),
            Action::Escape => self.escape(),

            Action::GoInbox => self.go_to(SpecialUse::Inbox),
            Action::GoSent => self.go_to(SpecialUse::Sent),
            Action::GoArchive => self.go_to(SpecialUse::Archive),
            Action::GoDrafts => {
                if !self.showing_drafts {
                    return self.update(Message::ShowDrafts);
                }
                Task::none()
            }
            Action::GoOutbox => {
                if !self.showing_outbox {
                    return self.update(Message::ShowOutbox);
                }
                Task::none()
            }

            Action::Snooze => {
                if self.selected_conversation.is_none() {
                    return Task::none();
                }
                self.update(Message::FolderDialogOpened(FolderDialog::Snooze))
            }
            Action::Label => {
                if self.selected_conversation.is_none() {
                    return Task::none();
                }
                let task = self.update(Message::FolderDialogOpened(FolderDialog::Label {
                    query: String::new(),
                    selected: 0,
                }));
                // The folder's table loads on the worker while the dialog is
                // already up.
                let load = match (self.connection.clone(), self.current_folder().cloned()) {
                    (Some(connection), Some(folder)) => cosmic::task::future(async move {
                        let result =
                            tokio::task::spawn_blocking(move || mail::labels(&connection, &folder))
                                .await
                                .unwrap_or_else(|why| Err(why.to_string()));
                        Message::LabelRowsLoaded(Box::new(result))
                    }),
                    _ => Task::none(),
                };
                Task::batch([task, load])
            }
            Action::MoveToFolder => {
                if self.selected_conversation.is_none() {
                    return Task::none();
                }
                self.update(Message::FolderDialogOpened(FolderDialog::Move {
                    query: String::new(),
                    selected: 0,
                }))
            }
            Action::NewFolder => self.update(Message::FolderDialogOpened(FolderDialog::Create {
                name: String::new(),
            })),
            Action::RenameFolder => match self.actionable_folder() {
                Some(folder) => {
                    let name = folder.leaf_name().to_owned();
                    self.update(Message::FolderDialogOpened(FolderDialog::Rename { name }))
                }
                None => Task::none(),
            },
            Action::DeleteFolder => match self.actionable_folder() {
                Some(_) => self.update(Message::FolderDialogOpened(FolderDialog::Delete)),
                None => Task::none(),
            },

            Action::Palette => {
                if self.palette.take().is_some() {
                    self.palette_rows.clear();
                    return Task::none();
                }
                self.palette = Some((String::new(), 0));
                self.refresh_palette_rows();
                cosmic::widget::text_input::focus(crate::ui::PALETTE_ID.clone())
            }
            Action::Rules => {
                self.open_rules_page();
                self.update(Message::ToggleContextPage(ContextPage::Rules))
            }
            Action::ToggleSidebar => {
                // Two flags, as libcosmic keeps for its own nav bar: one for a
                // window wide enough to hold the sidebar beside the content,
                // one for a narrow window. This flips whichever applies.
                if self.core.is_condensed() {
                    self.sidebar_shown_condensed = !self.sidebar_shown_condensed;
                } else {
                    self.sidebar_shown = !self.sidebar_shown;
                }
                self.sync_sidebar();
                Task::none()
            }
            Action::Shortcuts => self.update(Message::ToggleContextPage(ContextPage::Shortcuts)),
            Action::Settings => self.update(Message::ToggleContextPage(ContextPage::Settings)),
            Action::Accounts => self.update(Message::ToggleContextPage(ContextPage::Accounts)),
            Action::About => self.update(Message::ToggleContextPage(ContextPage::About)),
        }
    }

    /// Takes back the most recent reversible action.
    fn undo(&mut self) -> Task<Message> {
        let Some(entry) = self.undo_stack.pop() else {
            self.say(fl!("nothing-to-undo"));
            return Task::none();
        };
        let connection = entry.connection.clone();
        let description = entry.description.clone();

        // Taking a send back ends in a composer, not a status line, so it
        // reports through its own message.
        if let Reverse::CancelSend { id, folders } = entry.reverse {
            return cosmic::task::future(async move {
                let scope = Scope {
                    connection: connection.clone(),
                    folders,
                };
                let result =
                    tokio::task::spawn_blocking(move || mail::cancel_send(&connection, &id))
                        .await
                        .unwrap_or_else(|why| Err(why.to_string()));
                Message::SendCancelled(Box::new((scope, result)))
            });
        }

        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || match entry.reverse {
                Reverse::Flags { folder, previous } => {
                    mail::restore_flags(&connection, &folder, &previous)
                }
                Reverse::Unmove { folder, messages } => {
                    mail::unmove(&connection, &folder, &messages)
                }
                Reverse::CancelSend { .. } => unreachable!("handled above"),
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()));
            Message::Undone(result.map(|()| description))
        })
    }

    /// Moves the selection through the conversation list.
    fn step_selection(&mut self, by: isize) -> Task<Message> {
        match next_selection(self.selected_conversation, self.conversations.len(), by) {
            Some(next) => self.update(Message::ConversationSelected(next)),
            None => Task::none(),
        }
    }

    /// Selects a folder by its role.
    fn go_to(&mut self, role: SpecialUse) -> Task<Message> {
        self.showing_drafts = false;
        self.showing_outbox = false;
        let Some(index) = self
            .folders
            .iter()
            .position(|folder| folder.special_use == Some(role))
        else {
            self.say(fl!("no-such-folder"));
            return Task::none();
        };
        self.update(Message::FolderSelected(index))
    }

    /// Backs out of whatever is open, innermost first.
    ///
    /// The order is what makes one key enough: Escape in a composer closes the
    /// composer, not the window, and Escape with nothing open clears the
    /// search.
    fn escape(&mut self) -> Task<Message> {
        if self.folder_dialog.take().is_some() {
            self.move_rows.clear();
            return Task::none();
        }
        if self.palette.take().is_some() {
            self.palette_rows.clear();
            return Task::none();
        }
        // Escape in a window of its own closes that window — the composer
        // keeping what was typed, a detached message simply going away.
        // `on_escape` arrives without a window, so the focused one is the one
        // it was aimed at. Escape in the main window keeps working down the
        // list below.
        if let Some(id) = self.routed.or_else(|| self.focused_detached()) {
            return self.close_window(id);
        }
        if self.core.show_context() {
            self.core.set_show_context(false);
            return Task::none();
        }
        if self.is_searching() {
            return self.update(Message::SearchCleared);
        }
        if self.showing_drafts || self.showing_outbox {
            self.showing_drafts = false;
            self.showing_outbox = false;
            return Task::none();
        }
        Task::none()
    }

    fn is_searching(&self) -> bool {
        !self.search.trim().is_empty()
    }

    fn run_search(&mut self) -> Task<Message> {
        let (Some(connection), true) = (self.connection.clone(), self.is_searching()) else {
            self.results.clear();
            self.searching = false;
            return Task::none();
        };
        self.searching = true;
        let folders = self.folders.clone();
        let input = self.search.clone();

        cosmic::task::future(async move {
            let results = tokio::task::spawn_blocking(move || {
                mail::search(&connection, &folders, &input, SEARCH_LIMIT)
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()))
            .unwrap_or_else(|why| {
                tracing::warn!(why, "search failed");
                Vec::new()
            });
            Message::SearchFinished(results)
        })
    }

    /// Opens a search hit, switching folders if it is in another one.
    ///
    /// Switching is the point: a search that can only open what is already in
    /// front of you is a filter, not a search.
    fn open_hit(&mut self, index: usize) -> Task<Message> {
        let Some(hit) = self.results.get(index).cloned() else {
            return Task::none();
        };
        let Some(folder) = self
            .folders
            .iter()
            .position(|folder| folder.wire_name == hit.mailbox)
        else {
            self.say(fl!("hit-folder-gone"));
            return Task::none();
        };

        self.showing_drafts = false;
        self.selected_folder = Some(folder);
        self.reader_error = None;

        let (Some(connection), Some(folder)) =
            (self.connection.clone(), self.current_folder().cloned())
        else {
            return Task::none();
        };
        let uid = hit.uid;

        // The list behind the results is reloaded too, so leaving the search
        // lands in the folder the message is in rather than the one that was
        // showing when the search started.
        Task::batch([
            self.reload_conversations(),
            cosmic::task::future(async move {
                let result =
                    tokio::task::spawn_blocking(move || mail::open(&connection, &folder, uid))
                        .await
                        .unwrap_or_else(|why| Err(why.to_string()));
                Message::MessageOpened(Box::new(result))
            }),
        ])
    }

    fn reload_unified(&mut self) -> Task<Message> {
        cosmic::task::future(async move {
            let unified = tokio::task::spawn_blocking(|| {
                let connections = mail::all_connections();
                mail::unified_inbox(&connections)
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()))
            .unwrap_or_else(|why| {
                tracing::warn!(why, "could not build the unified inbox");
                Vec::new()
            });
            Message::UnifiedLoaded(unified)
        })
    }

    /// Opens a unified row by switching to its account and inbox.
    ///
    /// A switch rather than a side-channel read, for the same reason a search
    /// hit switches folders: everything the reader's buttons do — archive,
    /// delete, reply — operates on the selected account, and a reader showing
    /// one account's message while the sidebar claims another is a desync
    /// with buttons attached.
    fn open_unified(&mut self, index: usize) -> Task<Message> {
        let Some(entry) = self.unified.get(index) else {
            return Task::none();
        };
        let account_id = entry.account_id.clone();
        let uid = entry.conversation.newest_uid();

        self.showing_unified = false;
        let switch = if self.selected_account.as_deref() == Some(account_id.as_str()) {
            self.go_to(SpecialUse::Inbox)
        } else {
            self.update(Message::AccountSelected(account_id))
        };

        // The message itself, through the row's own connection: the account
        // switch reloads lists asynchronously, and the reader should not wait
        // on that to show what was clicked.
        let open = match (self.connection.clone(), uid) {
            (Some(connection), Some(uid)) => {
                let inbox = cosmic_pim_mail::folder::from_list_entry("INBOX", Some('/'), &[]);
                cosmic::task::future(async move {
                    let result =
                        tokio::task::spawn_blocking(move || mail::open(&connection, &inbox, uid))
                            .await
                            .unwrap_or_else(|why| Err(why.to_string()));
                    Message::MessageOpened(Box::new(result))
                })
            }
            _ => Task::none(),
        };
        Task::batch([switch, open])
    }

    fn reload_outbox(&mut self) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            self.outbox.clear();
            return Task::none();
        };
        cosmic::task::future(async move {
            let queued = tokio::task::spawn_blocking(move || mail::list_outbox(&connection))
                .await
                .unwrap_or_else(|why| Err(why.to_string()))
                .unwrap_or_else(|why| {
                    tracing::warn!(why, "could not list the outbox");
                    Vec::new()
                });
            Message::OutboxLoaded(queued)
        })
    }

    fn reload_drafts(&mut self) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            self.drafts.clear();
            self.foreign_drafts.clear();
            return Task::none();
        };
        let folder = mail::drafts_folder(&self.folders).cloned();
        cosmic::task::future(async move {
            let (drafts, foreign) = tokio::task::spawn_blocking(move || {
                let drafts = mail::list_drafts(&connection).unwrap_or_else(|why| {
                    tracing::warn!(why, "could not list drafts");
                    Vec::new()
                });
                let foreign = folder
                    .map(|folder| mail::foreign_drafts(&connection, &folder))
                    .transpose()
                    .unwrap_or_else(|why| {
                        tracing::warn!(why, "could not list the server's drafts");
                        None
                    })
                    .unwrap_or_default();
                (drafts, foreign)
            })
            .await
            .unwrap_or_default();
            Message::DraftsLoaded(drafts, foreign)
        })
    }

    /// Adopts a draft from the server's Drafts folder and opens it in a
    /// composer, as opening it from the folder's list used to.
    fn open_foreign_draft(&mut self, uid: u32) -> Task<Message> {
        let (Some(connection), Some(folder), Some(scope)) = (
            self.connection.clone(),
            mail::drafts_folder(&self.folders).cloned(),
            self.main_scope(),
        ) else {
            return Task::none();
        };
        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || {
                mail::edit_server_draft(&connection, &folder, uid)
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()));
            Message::ServerDraftOpened(Box::new((scope, result)))
        })
    }

    /// Reopens a saved draft, in a window of its own.
    fn open_draft(&mut self, id: &str) -> Task<Message> {
        let Some(connection) = self.connection.clone() else {
            return Task::none();
        };
        match mail::load_draft(&connection, id) {
            Ok(Some(draft)) => {
                let Some(scope) = self.main_scope() else {
                    return Task::none();
                };
                let mut composer = Composer::new(scope, draft, None);
                // Carried, so re-saving replaces this draft rather than
                // leaving the old one beside a new one.
                composer.draft_id = Some(id.to_owned());
                return self.open_composer(composer);
            }
            Ok(None) => self.say(fl!("draft-gone")),
            Err(why) => self.say(why),
        }
        Task::none()
    }

    fn with_composer(&mut self, edit: impl FnOnce(&mut Composer)) -> Task<Message> {
        if let Some(composer) = self.composer_mut() {
            edit(composer);
            composer.error = None;
        }
        Task::none()
    }

    fn send_draft(&mut self) -> Task<Message> {
        // Everything the model owns is read before the composer is borrowed:
        // the composer lives in a window now, so holding it means holding the
        // window map, which means holding the model.
        let grace = self.config.send_delay();

        let Some(composer) = self.composer_mut() else {
            return Task::none();
        };
        // Through its own account's server, filed in its own account's Sent.
        let connection = composer.scope.connection.clone();
        if composer.sending {
            return Task::none();
        }
        let draft = composer.outgoing();
        if let Some(problem) = draft.problem() {
            composer.error = Some(problem.to_owned());
            return Task::none();
        }
        composer.sending = true;
        composer.error = None;
        let answering = composer.answering.clone();
        let draft_id = composer.draft_id.clone();

        // With a grace configured, sending is scheduling: the message waits
        // out the delay in the outbox, where undo can still reach it.
        if grace > 0 {
            let not_before = chrono::Utc::now().timestamp_millis() + i64::from(grace) * 1_000;
            return self.schedule_send_at(not_before, true);
        }

        cosmic::task::future(async move {
            let sent = tokio::task::spawn_blocking(move || {
                mail::send(&connection, &draft, answering, draft_id.as_deref())
            })
            .await
            .unwrap_or_else(|why| mail::Sent::Uncertain(why.to_string()));
            Message::ComposeSent(Box::new(sent))
        })
    }

    /// Queues the composer's message to go at `not_before_ms`.
    fn schedule_send_at(&mut self, not_before_ms: i64, grace: bool) -> Task<Message> {
        let Some(composer) = self.composer_mut() else {
            return Task::none();
        };
        let draft = composer.outgoing();
        if let Some(problem) = draft.problem() {
            composer.error = Some(problem.to_owned());
            composer.sending = false;
            return Task::none();
        }
        composer.sending = true;
        composer.error = None;
        let draft_id = composer.draft_id.clone();
        // Carried into the queue, so the reply marks what it answers when it
        // goes, as an immediate send does.
        let answering = composer.answering.clone();
        let scope = composer.scope.clone();

        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || {
                mail::schedule_send(
                    &scope.connection,
                    draft_id.as_deref(),
                    &draft,
                    not_before_ms,
                    answering,
                )
                .map(|id| Scheduled {
                    scope,
                    id,
                    not_before_ms,
                    grace,
                })
            })
            .await
            .unwrap_or_else(|why| Err(why.to_string()));
            Message::SendScheduled(Box::new(result))
        })
    }

    fn composer_finished(&mut self, sent: mail::Sent) -> Task<Message> {
        let Some(composer) = self.composer_mut() else {
            return Task::none();
        };
        composer.sending = false;
        let scope = composer.scope.clone();
        match sent {
            mail::Sent::Ok => {
                // The window goes only on success. A failed send that took the
                // window and what the user wrote with it would be
                // unforgivable, and is the whole reason the composer stays
                // open below.
                let closed = self.discard_composer();
                self.say(fl!("sent"));
                // The sweep retires the sent draft's server mirror, in the
                // account it was sent from.
                return Task::batch([closed, self.reload_drafts(), Self::sweep_drafts_of(scope)]);
            }
            mail::Sent::Queued(why) => {
                // Gone from the screen, because the message is no longer the
                // user's problem: it is queued, durable, and will go out on
                // the next check.
                let closed = self.discard_composer();
                self.say(fl!("send-queued", reason = why));
                return Task::batch([closed, self.reload_outbox()]);
            }
            mail::Sent::Failed(why) => {
                composer.error = Some(fl!("send-failed", reason = why));
            }
            mail::Sent::Refused(why) => {
                // Not "try again": the server answered, and the same message
                // gets the same answer. The composer stays so it can change.
                composer.error = Some(fl!("send-rejected", reason = why));
            }
            mail::Sent::Unsendable(why) => {
                composer.error = Some(fl!("send-unsendable", reason = why));
            }
            mail::Sent::Uncertain(why) => {
                // Deliberately different words. "Try again" would be wrong
                // advice here: the message may already have arrived, and the
                // client must not be the thing that sends it twice.
                composer.error = Some(fl!("send-uncertain", reason = why));
            }
        }
        Task::none()
    }

    fn with_form(&mut self, edit: impl FnOnce(&mut MailForm)) -> Task<Message> {
        if let Some(form) = self.mail_form.as_mut() {
            edit(form);
            // Any edit invalidates the last validation failure.
            form.error = None;
        }
        Task::none()
    }

    fn with_add_form(&mut self, edit: impl FnOnce(&mut AddForm)) -> Task<Message> {
        if let Some(form) = self.add_form.as_mut() {
            edit(form);
            form.error = None;
        }
        Task::none()
    }

    /// Adds the account the form describes, with a password, on a worker:
    /// the servers are found from the address, or taken as the form names
    /// them, and the password is tried before anything is stored.
    fn confirm_add(&mut self) -> Task<Message> {
        let Some(form) = self.add_form.as_mut() else {
            return Task::none();
        };
        if form.adding {
            return Task::none();
        }
        let email = form.email.trim().to_owned();
        if !email.contains('@') {
            form.error = Some(fl!("add-needs-address"));
            return Task::none();
        }
        if form.password.is_empty() {
            form.error = Some(fl!("add-needs-password"));
            return Task::none();
        }
        let named = match form.servers.as_ref().map(ServerFields::endpoint) {
            None => None,
            Some(Ok(endpoint)) => Some(endpoint),
            Some(Err(why)) => {
                form.error = Some(why);
                return Task::none();
            }
        };
        form.adding = true;
        form.error = None;
        let (name, password) = (form.name.trim().to_owned(), form.password.clone());

        cosmic::task::future(async move {
            let result = tokio::task::spawn_blocking(move || match named {
                Some(servers) => mail::add_with_mail_servers(&name, &email, servers, &password),
                None => mail::add_with_password(&name, &email, &password),
            })
            .await
            .unwrap_or_else(|why| Err(mail::NotAdded::Failed(why.to_string())));
            Message::AddFormFinished(Box::new(result))
        })
    }

    /// The add form's account is stored, and opens; or the form asks for the
    /// servers nothing could find; or it says why not, with everything still
    /// typed in it.
    fn add_finished(&mut self, result: Result<String, mail::NotAdded>) -> Task<Message> {
        match result {
            Ok(id) => {
                self.add_form = None;
                self.accounts = load_accounts();
                self.update(Message::AccountSelected(id))
            }
            Err(why) => {
                if let Some(form) = self.add_form.as_mut() {
                    form.adding = false;
                    match why {
                        // Not a failure to report but a question to ask: the
                        // address is fine, and only its servers are unknown.
                        mail::NotAdded::NoServer(_) if form.servers.is_none() => {
                            form.servers = Some(ServerFields::default());
                            form.error = None;
                        }
                        why => form.error = Some(fl!("add-failed", reason = why.reason())),
                    }
                }
                Task::none()
            }
        }
    }

    /// Whether GNOME Online Accounts keeps the account `id`.
    fn is_online_account(&self, id: &str) -> bool {
        self.accounts
            .iter()
            .any(|account| account.id == id && account.online_account().is_some())
    }

    /// Forgets an account and its password.
    ///
    /// The mail already on disk stays: it is the user's, in maildir, and a
    /// removed account is not an instruction to delete it.
    fn remove_account(&mut self, id: &str) -> Task<Message> {
        let removed =
            AccountStore::open_default().and_then(|mut store| store.remove(id).map(|()| store));
        let store = match removed {
            Ok(store) => store,
            Err(why) => {
                self.say(why.to_string());
                return Task::none();
            }
        };
        self.accounts = store.accounts().to_vec();
        if self
            .mail_form
            .as_ref()
            .is_some_and(|form| form.account_id == id)
        {
            self.mail_form = None;
        }
        if self.selected_account.as_deref() != Some(id) {
            return Task::none();
        }
        // The window was showing the account just removed.
        self.leave_account()
    }

    fn save_form(&mut self) -> Task<Message> {
        let Some(form) = self.mail_form.as_ref() else {
            return Task::none();
        };
        let account_id = form.account_id.clone();

        // Written through the shared store, so Slate and Circle see the same
        // file the moment they next read it.
        let mut store = match AccountStore::open_default() {
            Ok(store) => store,
            Err(why) => return self.with_form(|form| form.error = Some(why.to_string())),
        };
        if let Err(why) = store_form(&mut store, form) {
            return self.with_form(|form| form.error = Some(why));
        }

        self.mail_form = None;
        self.accounts = store.accounts().to_vec();
        self.selected_account = Some(account_id);
        self.clear_mailbox_state();
        self.rebuild_connection();
        self.load_cached_folders()
    }
}

/// Writes the account form into `store`: the servers, and the password when
/// a new one was typed.
///
/// The password is the one credential an account's owner has to be able to
/// change. Without this the only remedy for a changed password was removing
/// the account and adding it again — a new account id, and with it the rules,
/// the queued sends, the snoozes and the drafts of the old one orphaned.
fn store_form(store: &mut AccountStore, form: &MailForm) -> Result<(), String> {
    let endpoint = MailEndpoint {
        from_address: form.from_address.trim().to_owned(),
        from_name: form.from_name.trim().to_owned(),
        aliases: form.aliases.clone(),
        ..form.servers.endpoint()?
    };
    store
        .set_mail_endpoint(&form.account_id, Some(endpoint))
        .map_err(|why| why.to_string())?;
    if form.uses_password && !form.password.is_empty() {
        store
            .set_password(&form.account_id, &form.password)
            .map_err(|why| why.to_string())?;
    }
    Ok(())
}

/// Where `j` or `k` moves the selection, or `None` when it does not move.
///
/// Clamped rather than wrapped. Wrapping from the end of a hundred-message list
/// Does this key press carry no modifier a shortcut would have claimed?
///
/// Bare keys mean bare. Every binding that wants a modifier is in the key-bind
/// map and is matched before this; anything still holding one is a combination
/// this build does not know, and letting it through to the single-letter path
/// fires the wrong verb — Ctrl+C is the universal copy key, not "compose".
/// Shift is exempt, because it is how `?` and `#` are typed at all.
fn bare(modifiers: &cosmic::iced::keyboard::Modifiers) -> bool {
    !modifiers.control() && !modifiers.alt() && !modifiers.logo()
}

/// back to its start is never what somebody holding `j` meant, and it is
/// disorienting in a way a stop at the end is not.
fn next_selection(current: Option<usize>, len: usize, by: isize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let last = len - 1;
    let next = match current {
        // A fresh list selects its newest message rather than doing nothing:
        // pressing `j` should visibly do something the first time.
        None => 0,
        Some(current) => {
            let moved = isize::try_from(current).unwrap_or(0).saturating_add(by);
            usize::try_from(moved.clamp(0, isize::try_from(last).unwrap_or(0))).unwrap_or(0)
        }
    };
    (Some(next) != current).then_some(next)
}

/// One menu entry for a registry action.
fn item(action: Action) -> menu::Item<MenuAction, String> {
    menu::Item::Button(action.label(), None, MenuAction(action))
}

/// Reads the address book off the UI thread.
fn load_address_book() -> Task<Message> {
    cosmic::task::future(async {
        let book = tokio::task::spawn_blocking(cosmic_pim_core::recipients::read_address_book)
            .await
            .unwrap_or_default();
        Message::AddressBookLoaded(std::sync::Arc::new(book))
    })
}

/// What a list of accounts read again from disk means for the account on
/// screen.
#[derive(Debug, PartialEq, Eq)]
enum Reloaded {
    /// It is there as it was, or there was none and there is none.
    Kept,
    /// It is there, and something about it was changed elsewhere.
    Edited,
    /// It is gone, or there was none and now there is one to show.
    Elsewhere,
}

fn reloaded(shown: Option<&Account>, accounts: &[Account]) -> Reloaded {
    let Some(shown) = shown else {
        return if accounts.is_empty() {
            Reloaded::Kept
        } else {
            Reloaded::Elsewhere
        };
    };
    match accounts.iter().find(|account| account.id == shown.id) {
        Some(now) if now == shown => Reloaded::Kept,
        Some(_) => Reloaded::Edited,
        None => Reloaded::Elsewhere,
    }
}

fn load_accounts() -> Vec<Account> {
    match AccountStore::open_default() {
        Ok(store) => store.accounts().to_vec(),
        Err(why) => {
            tracing::warn!(%why, "could not read the shared account store");
            Vec::new()
        }
    }
}

fn summarise(report: &SyncReport) -> String {
    let mut parts = vec![fl!(
        "sync-summary",
        fetched = report.fetched,
        pushed = report.pushed
    )];
    if report.sent > 0 {
        parts.push(fl!("sync-sent", count = report.sent));
    }
    if !report.failures.is_empty() {
        parts.push(fl!("sync-partial", count = report.failures.len()));
        for (folder, why) in &report.failures {
            tracing::warn!(folder, why, "a mailbox could not be synced");
        }
    }
    if report.stuck > 0 {
        parts.push(fl!("sync-stuck", count = report.stuck));
    }
    parts.extend(stopped_lines(&report.stopped));
    parts.join(" ")
}

/// What to say about sends the outbox stopped: a sentence per reason, since
/// each needs different advice — a refused message was not delivered and has
/// to change, one that may have been delivered must be checked first.
fn stopped_lines(stopped: &mail::StoppedSends) -> Vec<String> {
    let mut lines = Vec::new();
    if stopped.refused > 0 {
        lines.push(fl!("outbox-refused-count", count = stopped.refused));
    }
    if stopped.unsendable > 0 {
        lines.push(fl!("outbox-unsendable-count", count = stopped.unsendable));
    }
    if stopped.may_have_been_delivered > 0 {
        lines.push(fl!(
            "outbox-uncertain-count",
            count = stopped.may_have_been_delivered
        ));
    }
    if stopped.out_of_attempts > 0 {
        lines.push(fl!("outbox-given-up", count = stopped.out_of_attempts));
    }
    lines
}

/// The inverse of `Folder::local_name` — percent-decoding a maildir directory
/// name back into the wire name it was made from.
fn unescape_local_name(local: &str) -> Option<String> {
    let bytes = local.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = local.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Whether the sidebar shows, from the wide-window and narrow-window flags.
///
/// libcosmic's rule for its own nav bar: opened on a narrow window, the
/// sidebar stays open as the window grows; a window turning narrow starts
/// with it hidden. Moving the narrow flag into the wide one whenever the
/// window is wide gives both.
fn sidebar_shown(condensed: bool, wide: &mut bool, narrow: &mut bool) -> bool {
    if condensed {
        return *narrow;
    }
    if std::mem::take(narrow) {
        *wide = true;
    }
    *wide
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn the_sidebar_is_ours_and_libcosmics_nav_bar_stays_off() {
        let mut model = model();
        assert!(!model.core.nav_bar_active(), "it would pad an empty slot");
        assert!(model.sidebar_open);

        let _ = model.act(Action::ToggleSidebar);
        assert!(!model.sidebar_open);
        let _ = model.act(Action::ToggleSidebar);
        assert!(model.sidebar_open);
        assert!(!model.core.nav_bar_active());
    }

    #[test]
    fn a_narrow_window_starts_with_the_sidebar_hidden() {
        let (mut wide, mut narrow) = (true, false);
        assert!(sidebar_shown(false, &mut wide, &mut narrow));
        assert!(!sidebar_shown(true, &mut wide, &mut narrow));
        // Back to wide: the wide choice was never touched.
        assert!(sidebar_shown(false, &mut wide, &mut narrow));
    }

    #[test]
    fn a_sidebar_opened_on_a_narrow_window_stays_open_as_it_grows() {
        let (mut wide, mut narrow) = (false, false);
        assert!(!sidebar_shown(true, &mut wide, &mut narrow));
        narrow = true;
        assert!(sidebar_shown(true, &mut wide, &mut narrow));
        assert!(sidebar_shown(false, &mut wide, &mut narrow));
        assert!(wide && !narrow);
        // Narrow again: hidden, as on any window turning narrow.
        assert!(!sidebar_shown(true, &mut wide, &mut narrow));
    }

    #[test]
    fn hiding_on_a_wide_window_survives_a_narrow_spell() {
        let (mut wide, mut narrow) = (false, false);
        assert!(!sidebar_shown(true, &mut wide, &mut narrow));
        assert!(!sidebar_shown(false, &mut wide, &mut narrow));
    }

    /// A model with nothing read from disk: no accounts, so no connection,
    /// so every worker task is skipped and only the state machine runs.
    fn model() -> AppModel {
        AppModel::with_config(Core::default(), Config::default())
    }

    #[test]
    fn typing_a_recipient_completes_it_from_the_address_book_and_a_pick_fills_it_in() {
        let book = vec![cosmic_pim_core::recipients::Known {
            name: "Grace Hopper".to_owned(),
            address: "grace@navy.example".to_owned(),
        }];
        let mut composer = Composer::new(
            scope_of("a", Path::new("/nonexistent")),
            cosmic_pim_mail::Draft::new(cosmic_pim_mail::model::Mailbox::default()),
            None,
        );

        composer.type_recipients(RecipientField::Cc, "gra".to_owned(), &book);
        assert_eq!(composer.suggesting, Some(RecipientField::Cc));
        assert_eq!(composer.suggestions.len(), 1);

        assert_eq!(composer.accept_suggestion(0), Some(RecipientField::Cc));
        assert_eq!(composer.accept_suggestion(0), None, "picked twice");

        assert_eq!(composer.cc, "Grace Hopper <grace@navy.example>, ");
        assert!(composer.suggestions.is_empty());
        assert_eq!(
            parse_addresses(&composer.cc)[0].address,
            "grace@navy.example",
            "the completed text does not parse back to the address"
        );
    }

    fn account(id: &str) -> Account {
        let mut account = Account::new(id, "https://dav.example", "ada@example.com");
        account.id = id.to_owned();
        account
    }

    #[test]
    fn a_reloaded_list_is_followed_by_what_happened_to_the_account_on_screen() {
        let a = account("a");
        let b = account("b");

        // Another account added beside it, or nothing at all: as it was.
        assert_eq!(reloaded(Some(&a), std::slice::from_ref(&a)), Reloaded::Kept);
        assert_eq!(reloaded(Some(&a), &[b.clone(), a.clone()]), Reloaded::Kept);
        assert_eq!(reloaded(None, &[]), Reloaded::Kept);

        // Its server changed in the Accounts window.
        let mut moved = a.clone();
        moved.mail = Some(MailEndpoint::tls("imap.example.org"));
        assert_eq!(reloaded(Some(&a), &[moved]), Reloaded::Edited);

        // Removed elsewhere, with and without another to show.
        assert_eq!(
            reloaded(Some(&a), std::slice::from_ref(&b)),
            Reloaded::Elsewhere
        );
        assert_eq!(reloaded(Some(&a), &[]), Reloaded::Elsewhere);

        // The first account, added from the welcome page.
        assert_eq!(reloaded(None, &[a]), Reloaded::Elsewhere);
    }

    #[test]
    fn the_last_account_removed_elsewhere_leaves_the_welcome_page_and_no_mailbox() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut model = two_accounts(dir.path());
        model.accounts = vec![account("a")];
        model.watching = true;
        let watch = model.watch_generation;

        let _ = model.accounts_reloaded(Vec::new());

        assert!(model.accounts.is_empty(), "the welcome page is not shown");
        assert_eq!(model.selected_account, None);
        assert!(model.connection.is_none(), "still connected to the account");
        assert!(model.opened.is_none(), "its message is still open");
        assert!(model.folders.is_empty());
        assert!(!model.watching);
        assert_ne!(model.watch_generation, watch, "its watch was not retired");
    }

    #[test]
    fn an_account_added_beside_the_one_on_screen_changes_nothing_on_screen() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut model = two_accounts(dir.path());
        model.accounts = vec![account("a")];

        let _ = model.accounts_reloaded(vec![account("a"), account("b")]);

        assert_eq!(model.accounts.len(), 2);
        assert_eq!(model.selected_account.as_deref(), Some("a"));
        assert!(model.opened.is_some(), "the open message was closed");
        assert!(model.connection.is_some());
    }

    #[test]
    fn without_the_accounts_window_the_welcome_button_opens_the_built_in_form() {
        // A desktop without the Accounts window installed must still be able
        // to add an account from the welcome page.
        let mut model = model();
        model.accounts_window = "/nonexistent/magnetar-accounts";

        let _ = model.dispatch(Message::SetUpAccount);

        assert!(matches!(model.context_page, ContextPage::Accounts));
        assert!(model.core.show_context());
    }

    #[test]
    fn with_the_accounts_window_the_welcome_button_leaves_the_form_closed() {
        // `true` stands in for the Accounts window: it starts.
        let mut model = model();
        model.accounts_window = "true";

        let _ = model.dispatch(Message::SetUpAccount);

        assert!(!model.core.show_context());
    }

    #[test]
    fn without_circle_the_sender_link_says_so() {
        let mut model = model();
        model.contacts_app = "/nonexistent/circle";

        let _ = model.dispatch(Message::ShowSender("ada@example.com".into()));

        assert_eq!(model.pending_toasts.len(), 1);
        assert!(
            model.pending_toasts[0].contains("Circle"),
            "{:?}",
            model.pending_toasts
        );
    }

    #[test]
    fn an_attachment_that_was_not_opened_says_why() {
        let mut model = model();

        let _ = model.dispatch(Message::AttachmentStaged(Err(mail::NotOpened::Disguised(
            "invoice.pdf".into(),
        ))));
        let _ = model.dispatch(Message::AttachmentStaged(Err(mail::NotOpened::NotOffered(
            "run.sh".into(),
        ))));

        assert_eq!(model.pending_toasts.len(), 2);
        assert!(model.pending_toasts[0].contains("invoice.pdf"));
        assert!(model.pending_toasts[1].contains("run.sh"));
        assert_ne!(model.pending_toasts[0], model.pending_toasts[1]);
    }

    fn folder(name: &str) -> Folder {
        cosmic_pim_mail::folder::from_list_entry(name, Some('/'), &[])
    }

    fn synced(model: &mut AppModel, mut folders: Vec<Folder>) {
        cosmic_pim_mail::folder::sort_for_display(&mut folders);
        let _ = model.dispatch(Message::SyncFinished(Box::new(Ok(SyncReport {
            folders,
            ..SyncReport::default()
        }))));
    }

    #[test]
    fn a_sync_that_reorders_the_folders_keeps_the_one_that_was_open() {
        // Before the first sync the sidebar is the folders with a maildir on
        // disk; the server's list also has the ones never synced from. The
        // selection is a position, and kept as one it moved to whichever
        // folder took that place — and Rename and Delete act on it.
        let mut model = model();
        model.folders = vec![folder("INBOX"), folder("Projects")];
        model.selected_folder = Some(1);

        synced(
            &mut model,
            vec![folder("INBOX"), folder("Accounts"), folder("Projects")],
        );

        assert_eq!(
            model.current_folder().map(|f| f.wire_name.as_str()),
            Some("Projects"),
            "the sync switched the open folder"
        );
    }

    #[test]
    fn a_folder_that_left_the_server_is_not_replaced_by_its_neighbour() {
        let mut model = model();
        model.folders = vec![folder("INBOX"), folder("Old")];
        model.selected_folder = Some(1);

        synced(&mut model, vec![folder("INBOX"), folder("Zeta")]);

        assert_eq!(
            model.current_folder().map(|f| f.wire_name.as_str()),
            Some("INBOX"),
            "a vanished folder's place went to an unrelated one"
        );
    }

    #[test]
    fn a_delivery_failure_found_after_a_sync_is_said_where_the_user_is_looking() {
        // The status line is drawn only inside the Accounts drawer, so a
        // bounce written there alone was a bounce nobody saw.
        let mut model = model();
        let report = mail::RulesReport {
            bounces: vec![("ada@example.com".into(), "550 5.1.1".into())],
            ..mail::RulesReport::default()
        };

        let _ = model.dispatch(Message::RulesApplied(Box::new(Ok(Some(report)))));

        assert_eq!(
            model.pending_toasts.len(),
            1,
            "the bounce was not announced"
        );
    }

    /// Runs a task to completion and returns what it said back to the app.
    ///
    /// The workers are real: the blocking closures run against the maildir
    /// they were given. Window and clipboard requests have no runtime to
    /// answer them here and are dropped, which ends the tasks waiting on them.
    fn run(task: Task<Message>) -> Vec<Message> {
        use cosmic::iced::futures::StreamExt;
        use cosmic::iced::runtime::Action as Runtime;
        let Some(stream) = cosmic::iced::runtime::task::into_stream(task) else {
            return Vec::new();
        };
        tokio::runtime::Runtime::new().expect("a runtime").block_on(
            stream
                .filter_map(|action| async move {
                    match action {
                        Runtime::Output(cosmic::Action::App(message)) => Some(message),
                        _ => None,
                    }
                })
                .collect(),
        )
    }

    fn archive() -> Folder {
        let mut archive = folder("Archive");
        archive.special_use = Some(SpecialUse::Archive);
        archive
    }

    fn scope_of(account_id: &str, root: &Path) -> Scope {
        Scope {
            connection: mail::offline_connection(account_id, root),
            folders: vec![folder("INBOX"), archive()],
        }
    }

    /// Delivers one message from Ada into an account's INBOX, as uid 1.
    fn deliver(connection: &Connection, subject: &str) {
        use cosmic_pim_mail::store::MailStore as _;
        let raw = format!(
            "Message-ID: <{subject}@x>\r\nFrom: Ada <ada@example.com>\r\n\
             To: {}\r\nSubject: {subject}\r\n\
             Date: Mon, 3 Feb 2025 09:00:00 +0000\r\n\r\nHello.\r\n",
            connection.identities[0].address
        );
        let mut store = cosmic_pim_mail::maildir::MaildirStore::open(inbox_path(connection))
            .expect("open the maildir");
        store
            .upsert(&cosmic_pim_mail::store::RemoteMessage {
                uid: 1,
                flags: Flags::default(),
                raw: raw.into_bytes(),
                internal_date_ms: 60_000,
            })
            .expect("deliver");
    }

    fn inbox_path(connection: &Connection) -> std::path::PathBuf {
        cosmic_pim_mail::maildir::mailbox_path(
            &connection.root,
            &connection.account_id,
            &folder("INBOX"),
        )
    }

    fn in_inbox(connection: &Connection) -> bool {
        use cosmic_pim_mail::store::MailStore as _;
        cosmic_pim_mail::maildir::MaildirStore::open(inbox_path(connection))
            .expect("open")
            .raw(1)
            .expect("read")
            .is_some()
    }

    /// A model showing account `a`'s inbox with its one message open, and
    /// account `b` beside it in the same root.
    fn two_accounts(root: &Path) -> AppModel {
        let a = mail::offline_connection("a", root);
        deliver(&a, "for-a");
        deliver(&mail::offline_connection("b", root), "for-b");

        let mut model = model();
        model.selected_account = Some("a".into());
        model.folders = vec![folder("INBOX"), archive()];
        model.selected_folder = Some(0);
        model.conversations = mail::conversations(&a, &folder("INBOX"))
            .expect("the inbox")
            .0;
        model.selected_conversation = Some(0);
        model.opened = Some(mail::open(&a, &folder("INBOX"), 1).expect("open"));
        model.connection = Some(a);
        model
    }

    /// What `AccountSelected` does to the model, without the account store
    /// and keyring it reads the new connection from.
    fn switch_to_b(model: &mut AppModel, root: &Path) {
        model.selected_account = Some("b".into());
        model.undo_stack.clear();
        model.clear_mailbox_state();
        model.connection = Some(mail::offline_connection("b", root));
        model.folders = vec![folder("INBOX"), archive()];
    }

    fn only_window(model: &AppModel) -> window::Id {
        assert_eq!(model.windows.len(), 1, "expected exactly one window");
        *model.windows.keys().next().expect("a window")
    }

    #[test]
    fn a_detached_message_is_filed_in_its_own_account_after_the_sidebar_moves_on() {
        // A window of its own is the point of the type: the list moves on.
        // Archive pressed there after switching accounts used to act through
        // the selected account — moving whichever of *its* messages shared
        // the UID, and queueing that move for its server.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let mut model = two_accounts(root);
        let _ = model.detach_opened();
        let id = only_window(&model);

        switch_to_b(&mut model, root);
        let said = run(model.dispatch(Message::InWindow(id, Box::new(Message::Archive))));

        assert!(
            !in_inbox(&mail::offline_connection("a", root)),
            "a's message was not archived"
        );
        assert!(
            in_inbox(&mail::offline_connection("b", root)),
            "the other account's message with the same UID was archived"
        );

        // And the undo puts it back where it came from, in its own account.
        for message in said {
            let _ = model.dispatch(message);
        }
        let _ = run(model.undo());
        assert!(
            in_inbox(&mail::offline_connection("a", root)),
            "the undo did not return a's message"
        );
    }

    #[test]
    fn a_detached_message_is_flagged_in_its_own_account_after_the_sidebar_moves_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let mut model = two_accounts(root);
        let _ = model.detach_opened();
        let id = only_window(&model);

        switch_to_b(&mut model, root);
        let _ = run(model.dispatch(Message::InWindow(id, Box::new(Message::ToggleFlagged))));

        let flagged = |account: &str| {
            mail::open(
                &mail::offline_connection(account, root),
                &folder("INBOX"),
                1,
            )
            .expect("open")
            .flags
            .flagged
        };
        assert!(flagged("a"), "a's message was not flagged");
        assert!(
            !flagged("b"),
            "the other account's message was flagged instead"
        );
    }

    #[test]
    fn a_reply_written_before_switching_accounts_goes_out_from_its_own_account() {
        // Replying, then looking at another account while writing, is
        // ordinary. The reply used to be queued in whichever account was
        // selected when Send was pressed — out over that account's server,
        // with the first account's address on its From line.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let mut model = two_accounts(root);
        let _ = model.dispatch(Message::Reply { all: false });
        let id = only_window(&model);

        switch_to_b(&mut model, root);
        // The default grace delay, so the send is a scheduled one.
        let said = run(model.dispatch(Message::InWindow(id, Box::new(Message::ComposeSend))));

        let a = mail::offline_connection("a", root);
        let queued = mail::list_outbox(&a).expect("a's outbox");
        assert_eq!(
            queued.len(),
            1,
            "the reply is not in its own account's outbox"
        );
        assert_eq!(queued[0].draft.from.address, "me@a.example");
        assert!(
            mail::list_outbox(&mail::offline_connection("b", root))
                .expect("b's outbox")
                .is_empty(),
            "the reply was queued in the account the sidebar moved to"
        );

        // Taken back with undo, it reopens in its own account, still a reply.
        for message in said {
            let _ = model.dispatch(Message::InWindow(id, Box::new(message)));
        }
        for message in run(model.undo()) {
            let _ = model.dispatch(message);
        }
        let reopened = model
            .windows
            .values()
            .find_map(|detached| match detached {
                Detached::Compose(composer) => Some(composer),
                Detached::Read(_) => None,
            })
            .expect("the undo reopened the composer");
        assert_eq!(reopened.scope.connection.account_id, "a");
        assert!(
            reopened.answering.is_some(),
            "the reopened reply forgot what it answers"
        );
        assert!(mail::list_outbox(&a).expect("a's outbox").is_empty());
    }

    #[test]
    fn a_refused_send_is_not_announced_as_perhaps_delivered() {
        let lines = stopped_lines(&mail::StoppedSends {
            refused: 1,
            ..mail::StoppedSends::default()
        });
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("refused"), "{lines:?}");
        assert!(!lines[0].contains("may have been delivered"), "{lines:?}");

        let lines = stopped_lines(&mail::StoppedSends {
            may_have_been_delivered: 2,
            out_of_attempts: 1,
            ..mail::StoppedSends::default()
        });
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("may have been delivered"), "{lines:?}");
        assert!(stopped_lines(&mail::StoppedSends::default()).is_empty());
    }

    #[test]
    fn a_message_the_server_refuses_stays_in_the_composer_and_is_not_queued() {
        // A permanent refusal — bad credentials, a recipient the server will
        // not take — is not a network blip: queued, it would be refused again
        // on every retry while the composer that could fix it was gone.
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let mut model = two_accounts(root);
        let _ = model.dispatch(Message::Reply { all: false });
        let id = only_window(&model);

        let _ = model.dispatch(Message::InWindow(
            id,
            Box::new(Message::ComposeSent(Box::new(mail::Sent::Refused(
                "550 5.1.1 no such user".into(),
            )))),
        ));

        let Some(Detached::Compose(composer)) = model.windows.get(&id) else {
            panic!("the composer closed on a refusal");
        };
        assert!(!composer.sending);
        assert!(
            composer
                .error
                .as_deref()
                .is_some_and(|error| error.contains("550 5.1.1")
                    && error.contains("refused")
                    && !error.contains("may or may not")),
            "the refusal was not shown as one: {:?}",
            composer.error
        );
        assert!(
            mail::list_outbox(&mail::offline_connection("a", root))
                .expect("outbox")
                .is_empty(),
            "a refused message was queued"
        );
    }

    #[test]
    fn a_draft_closed_after_switching_accounts_is_kept_in_its_own_account() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let mut model = two_accounts(root);
        let _ = model.dispatch(Message::Reply { all: false });
        let id = only_window(&model);

        switch_to_b(&mut model, root);
        let _ = run(model.dispatch(Message::InWindow(id, Box::new(Message::ComposeCancel))));

        assert_eq!(
            mail::list_drafts(&mail::offline_connection("a", root))
                .expect("a's drafts")
                .len(),
            1,
            "the draft is not in its own account"
        );
        assert!(
            mail::list_drafts(&mail::offline_connection("b", root))
                .expect("b's drafts")
                .is_empty(),
            "the draft was saved into the account the sidebar moved to"
        );
    }

    #[test]
    fn a_composer_offers_its_own_accounts_identities() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let mut model = two_accounts(root);
        let _ = model.dispatch(Message::Compose);
        let id = only_window(&model);

        switch_to_b(&mut model, root);

        let Some(Detached::Compose(composer)) = model.windows.get(&id) else {
            panic!("the composer window is gone");
        };
        assert_eq!(composer.identity_labels.len(), 1);
        assert_eq!(
            composer.identity_labels[0], "Me at a",
            "the From choices are another account's: {:?}",
            composer.identity_labels
        );
    }

    /// Account `a` selected, with one message scheduled in its outbox.
    fn one_queued(root: &Path) -> (AppModel, String) {
        let mut model = two_accounts(root);
        let a = model.connection.clone().expect("a");
        let mut draft = cosmic_pim_mail::Draft::new(a.identities[0].clone());
        draft.to = parse_addresses("ada@example.com");
        draft.subject = "Later".into();
        let id = mail::schedule_send(&a, None, &draft, i64::MAX / 2, None).expect("schedule");
        model.outbox = mail::list_outbox(&a).expect("outbox");
        (model, id)
    }

    #[test]
    fn discarding_a_queued_message_asks_first() {
        // The queued message is the only copy of what was written, and the
        // trash icon on its row deleted it on one click.
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut model, id) = one_queued(dir.path());
        let a = model.connection.clone().expect("a");

        let _ = model.dispatch(Message::QueuedDiscarded(id.clone()));
        assert!(
            matches!(
                model.folder_dialog,
                Some(FolderDialog::DiscardQueued { .. })
            ),
            "no confirmation was asked for"
        );
        assert_eq!(
            mail::list_outbox(&a).expect("outbox").len(),
            1,
            "discarded unasked"
        );

        let _ = run(model.dispatch(Message::FolderDialogConfirmed));
        assert!(mail::list_outbox(&a).expect("outbox").is_empty());
    }

    #[test]
    fn a_queued_message_can_be_taken_back_into_a_composer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut model, id) = one_queued(dir.path());
        let a = model.connection.clone().expect("a");

        for message in run(model.dispatch(Message::QueuedEdited(id))) {
            let _ = model.dispatch(message);
        }

        assert!(mail::list_outbox(&a).expect("outbox").is_empty());
        let Some(Detached::Compose(composer)) = model.windows.values().next() else {
            panic!("no composer opened");
        };
        assert_eq!(composer.draft.subject, "Later");
    }

    #[test]
    fn deleting_a_draft_asks_first() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut model = two_accounts(dir.path());
        let a = model.connection.clone().expect("a");
        let mut draft = cosmic_pim_mail::Draft::new(a.identities[0].clone());
        draft.subject = "Half written".into();
        let id = mail::save_draft(&a, None, &draft).expect("save");
        model.drafts = mail::list_drafts(&a).expect("drafts");

        let _ = model.dispatch(Message::DraftDeleted(id));
        assert!(
            matches!(model.folder_dialog, Some(FolderDialog::DeleteDraft { .. })),
            "no confirmation was asked for"
        );
        assert_eq!(
            mail::list_drafts(&a).expect("drafts").len(),
            1,
            "deleted unasked"
        );

        let _ = model.dispatch(Message::FolderDialogConfirmed);
        assert!(mail::list_drafts(&a).expect("drafts").is_empty());
    }

    #[test]
    fn removing_an_account_says_what_it_leaves_unsent() {
        // Its queued messages would never go: nothing sends from an account
        // that is gone. The confirmation did not say so.
        let dir = tempfile::tempdir().expect("tempdir");
        let (mut model, _) = one_queued(dir.path());

        let _ = model.dispatch(Message::AccountRemove("a".into()));

        assert!(
            matches!(
                model.folder_dialog,
                Some(FolderDialog::RemoveAccount { queued: 1, .. })
            ),
            "the confirmation does not count the unsent message"
        );
    }

    fn online_account() -> Account {
        Account::for_online_account("Google", "ada@gmail.com", "google", "account_1_0")
            .expect("a plain GOA id")
    }

    #[test]
    fn an_account_online_accounts_keeps_is_managed_in_the_accounts_window() {
        // Removed here, it came back at the next link.
        let mut model = model();
        let account = online_account();
        let id = account.id.clone();
        model.accounts = vec![account];
        model.accounts_window = "true";

        let _ = model.dispatch(Message::AccountRemove(id));

        assert!(model.folder_dialog.is_none(), "offered to remove it here");
        assert_eq!(model.status, None, "the Accounts window opened");
        assert_eq!(model.accounts.len(), 1);
    }

    #[test]
    fn without_the_accounts_window_an_online_account_says_where_it_is_kept() {
        let mut model = model();
        let account = online_account();
        let id = account.id.clone();
        model.accounts = vec![account];
        model.accounts_window = "/nonexistent/magnetar-accounts";

        let _ = model.dispatch(Message::AccountRemove(id));

        assert!(model.folder_dialog.is_none(), "offered to remove it here");
        let said = model.status.clone().unwrap_or_default();
        assert!(said.contains("GNOME Online Accounts"), "{said}");
        assert_eq!(model.accounts.len(), 1);
    }

    #[test]
    fn a_rule_that_does_nothing_is_not_added() {
        let mut model = model();
        model.rule_form.contains = "newsletter".into();

        let _ = model.dispatch(Message::RuleFormSubmitted);
        assert!(model.rules.is_empty(), "a rule with no action was added");

        model.rule_form.mark_read = true;
        let _ = model.dispatch(Message::RuleFormSubmitted);
        assert_eq!(model.rules.len(), 1);
    }

    /// An account store in `dir`, whose secrets never reach the keyring.
    fn private_store(dir: &Path) -> AccountStore {
        let secrets = cosmic_pim_accounts::SecretStore::open_envelope_only("envelope-test", dir);
        AccountStore::open(&dir.join("accounts.toml"), secrets).expect("the store")
    }

    #[test]
    fn a_stored_password_can_be_changed_without_removing_the_account() {
        // There was no way to change it: the only remedy for a changed
        // password was removing the account and adding it again, under a new
        // id, orphaning its rules, queued sends, snoozes and drafts.
        let dir = tempfile::tempdir().expect("tempdir");
        let mut store = private_store(dir.path());
        let mut account = Account::new("Work", "https://dav.example/", "me@example.com");
        account.mail = Some(MailEndpoint::tls("imap.example.com"));
        let id = account.id.clone();
        store.add(account.clone(), "old").expect("add");

        let mut form = MailForm::new(&account);
        assert!(form.uses_password);
        store_form(&mut store, &form).expect("save with the field empty");
        assert_eq!(
            store.password(&id).expect("read").as_deref(),
            Some("old"),
            "an empty field replaced the stored password"
        );

        form.password = "new".into();
        store_form(&mut store, &form).expect("save");
        assert_eq!(store.password(&id).expect("read").as_deref(), Some("new"));
        assert_eq!(
            store.accounts().len(),
            1,
            "the account was not edited in place"
        );
    }

    #[test]
    fn a_modifier_stops_a_letter_from_firing_its_bare_shortcut() {
        use cosmic::iced::keyboard::Modifiers;

        assert!(
            bare(&Modifiers::empty()),
            "an unmodified letter is a shortcut"
        );
        // Shift is how the punctuation shortcuts are typed at all.
        assert!(bare(&Modifiers::SHIFT), "shift is part of typing `?`");

        // The bug this guards: without it, `c` is reached through Ctrl+C and
        // the copy key opens the composer.
        assert!(!bare(&Modifiers::CTRL), "ctrl+c must not compose");
        assert!(!bare(&Modifiers::ALT), "alt+j must not move the selection");
        assert!(
            !bare(&Modifiers::LOGO),
            "super+k must not move the selection"
        );
        assert!(!bare(&(Modifiers::CTRL | Modifiers::SHIFT)));
    }

    #[test]
    fn an_account_the_server_refused_leaves_the_form_as_it_was_typed() {
        let mut model = model();
        model.add_form = Some(AddForm {
            name: "Ada".into(),
            email: "ada@example.test".into(),
            password: "wrong".into(),
            adding: true,
            ..AddForm::default()
        });

        let _ = model.dispatch(Message::AddFormFinished(Box::new(Err(
            mail::NotAdded::Failed("the password was not accepted: Invalid credentials".into()),
        ))));

        let form = model.add_form.as_ref().expect("the form stays open");
        assert!(!form.adding, "the form still says it is adding");
        assert_eq!(form.email, "ada@example.test");
        assert_eq!(form.password, "wrong", "what was typed is kept to correct");
        let error = form.error.as_deref().unwrap_or_default();
        assert!(error.contains("not accepted"), "{error}");
        assert!(error.contains("Nothing was saved"), "{error}");
        assert!(model.accounts.is_empty());
    }

    #[test]
    fn an_address_whose_servers_cannot_be_found_asks_for_them() {
        let mut model = model();
        model.add_form = Some(AddForm {
            name: "Ada".into(),
            email: "ada@nowhere.example".into(),
            password: "secret".into(),
            adding: true,
            ..AddForm::default()
        });

        let _ = model.dispatch(Message::AddFormFinished(Box::new(Err(
            mail::NotAdded::NoServer("no mail server could be found".into()),
        ))));

        let form = model.add_form.as_ref().expect("the form stays open");
        assert!(!form.adding);
        assert_eq!(form.error, None, "a question, not a failure");
        assert_eq!(form.servers, Some(ServerFields::default()));
        assert_eq!(form.email, "ada@nowhere.example");
        assert_eq!(form.password, "secret", "what was typed is kept");
        assert!(!form.can_add(), "no incoming server named yet");

        let _ = model.dispatch(Message::AddFormServer(ServerEdit::Host(
            "mail.nowhere.example".into(),
        )));
        let _ = model.dispatch(Message::AddFormServer(ServerEdit::SmtpTransport(
            Transport::StartTls,
        )));
        let form = model.add_form.as_ref().expect("open");
        let servers = form.servers.as_ref().expect("still asked for");
        assert_eq!(servers.host, "mail.nowhere.example");
        assert_eq!(servers.smtp_port, "587", "the port follows the encryption");
        assert!(form.can_add());

        // With the servers named, "none found" is the servers' answer — JMAP
        // with no session address — and is said, not asked again.
        model.add_form.as_mut().expect("open").adding = true;
        let _ = model.dispatch(Message::AddFormFinished(Box::new(Err(
            mail::NotAdded::NoServer("no JMAP session address".into()),
        ))));
        let form = model.add_form.as_ref().expect("open");
        let error = form.error.as_deref().unwrap_or_default();
        assert!(error.contains("no JMAP session address"), "{error}");
        assert!(error.contains("Nothing was saved"), "{error}");
        assert!(form.servers.is_some(), "what was named is kept to correct");
        assert!(model.accounts.is_empty());
    }

    #[test]
    fn servers_named_for_one_domain_are_dropped_for_another() {
        let mut model = model();
        model.add_form = Some(AddForm {
            email: "ada@nowhere.example".into(),
            servers: Some(ServerFields {
                host: "mail.nowhere.example".into(),
                ..ServerFields::default()
            }),
            ..AddForm::default()
        });

        // The same domain, retyped: what was named stays.
        let _ = model.dispatch(Message::AddFormEmailChanged(
            "grace@Nowhere.Example ".into(),
        ));
        assert!(model.add_form.as_ref().expect("open").servers.is_some());

        let _ = model.dispatch(Message::AddFormEmailChanged("ada@elsewhere.example".into()));
        assert_eq!(model.add_form.as_ref().expect("open").servers, None);
    }

    #[test]
    fn named_servers_become_an_endpoint_for_the_protocol_chosen() {
        let mut fields = ServerFields {
            host: " pop.nowhere.example ".into(),
            port: "995".into(),
            username: "  ".into(),
            ..ServerFields::default()
        };
        fields.edit(ServerEdit::Protocol(MailProtocol::Pop3));

        let endpoint = fields.endpoint().expect("valid ports");
        assert_eq!(endpoint.protocol, MailProtocol::Pop3);
        assert_eq!(endpoint.pop3_host, "pop.nowhere.example");
        assert_eq!(endpoint.pop3_port, 995);
        assert_eq!(
            endpoint.imap_username, None,
            "an empty login is the account's"
        );
        assert_eq!(endpoint.smtp_port, 465);

        fields.smtp_port = "smtp".into();
        assert!(fields.endpoint().is_err());
        assert!(!fields.is_complete());
    }

    /// A POP3 endpoint as a provider manifest describes it: the POP3 fields
    /// only, nothing in the IMAP ones.
    fn pop3_only() -> MailEndpoint {
        MailEndpoint {
            protocol: MailProtocol::Pop3,
            pop3_host: "pop.nowhere.example".into(),
            pop3_port: 110,
            pop3_transport: Transport::StartTls,
            ..MailEndpoint::tls("")
        }
    }

    #[test]
    fn a_pop3_account_opens_with_its_pop3_server_in_the_form() {
        // The form read the IMAP fields whatever the protocol, so an account
        // from a manifest that fills only the POP3 ones opened with an empty
        // server, and saving it as shown would have stored that.
        let mut account = Account::new("Ada", "", "ada@nowhere.example");
        account.mail = Some(pop3_only());

        let form = MailForm::new(&account);

        assert_eq!(form.servers.protocol, MailProtocol::Pop3);
        assert_eq!(form.servers.host, "pop.nowhere.example");
        assert_eq!(form.servers.port, "110");
        assert_eq!(form.servers.transport, Transport::StartTls);
    }

    #[test]
    fn a_pop3_provider_fills_the_form_with_its_pop3_server() {
        let mut form = MailForm::new(&Account::new("Ada", "", "ada@nowhere.example"));

        form.apply_endpoint(&pop3_only());

        assert_eq!(form.servers.protocol, MailProtocol::Pop3);
        assert_eq!(form.servers.host, "pop.nowhere.example");
        assert_eq!(form.servers.port, "110");
        assert_eq!(form.servers.transport, Transport::StartTls);
    }

    #[test]
    fn the_add_form_needs_a_whole_address_and_a_password() {
        let mut form = AddForm {
            email: "ada".to_owned(),
            password: "hunter2".to_owned(),
            ..AddForm::default()
        };
        assert!(!form.can_add());
        form.email = "ada@example.org".to_owned();
        assert!(form.can_add());
        form.password.clear();
        assert!(!form.can_add());
        form.password = "hunter2".to_owned();
        form.adding = true;
        assert!(
            !form.can_add(),
            "not twice while the first is on the network"
        );
    }

    #[test]
    fn the_add_form_hides_the_password_only_when_a_sign_in_can_actually_happen() {
        let mut form = AddForm {
            provider: Some(mail::ProviderNote {
                name: "Google".to_owned(),
                hint: None,
                uses_sign_in: true,
                sign_in_ready: false,
            }),
            ..AddForm::default()
        };
        // No client id: the browser route is shut, and an app password over
        // IMAP is the one way in, so the field has to be there.
        assert!(!form.wants_sign_in());
        form.provider.as_mut().unwrap().sign_in_ready = true;
        assert!(form.wants_sign_in());
    }

    #[test]
    fn maildir_directory_names_round_trip_back_to_wire_names() {
        // The cached-folder path depends on this being exact: a name that does
        // not round-trip produces a folder the server has never heard of.
        for wire in [
            "INBOX",
            "INBOX.Projects.Alpha",
            "&A6ADsQPBA7EDuwOuA8ADxAO1A8I-",
            "[Gmail]/All Mail",
            "Work/2024",
        ] {
            let folder = cosmic_pim_mail::folder::from_list_entry(wire, Some('/'), &[]);
            assert_eq!(
                unescape_local_name(&folder.local_name()).as_deref(),
                Some(wire),
                "{wire}"
            );
        }
    }

    #[test]
    fn stepping_the_selection_starts_at_the_top_and_stops_at_the_ends() {
        // Pressing `j` on a fresh list must visibly do something.
        assert_eq!(next_selection(None, 3, 1), Some(0));
        assert_eq!(next_selection(None, 3, -1), Some(0));

        assert_eq!(next_selection(Some(0), 3, 1), Some(1));
        assert_eq!(next_selection(Some(2), 3, -1), Some(1));

        // Clamped, not wrapped: holding `j` at the bottom of a long list must
        // not jump back to the top.
        assert_eq!(next_selection(Some(2), 3, 1), None);
        assert_eq!(next_selection(Some(0), 3, -1), None);
    }

    #[test]
    fn stepping_an_empty_list_does_nothing_rather_than_panicking() {
        assert_eq!(next_selection(None, 0, 1), None);
        assert_eq!(next_selection(Some(0), 0, -1), None);
    }

    #[test]
    fn address_fields_accept_both_shapes_people_actually_type() {
        let parsed = parse_addresses("ada@example.com, Bob Smith <Bob@Example.NET> ,, cleo@x.org");
        assert_eq!(parsed.len(), 3, "{parsed:?}");
        assert_eq!(parsed[0].address, "ada@example.com");
        assert_eq!(parsed[0].name, None);
        assert_eq!(parsed[1].name.as_deref(), Some("Bob Smith"));
        assert_eq!(
            parsed[1].address, "bob@example.net",
            "the address was not folded, so it will not match an address book"
        );
        assert_eq!(parsed[2].address, "cleo@x.org");
    }

    #[test]
    fn an_empty_address_field_yields_no_recipients_rather_than_a_blank_one() {
        // A blank Cc must not become an unsendable draft.
        assert!(parse_addresses("").is_empty());
        assert!(parse_addresses("  ,  , ").is_empty());
    }

    #[test]
    fn a_comma_in_a_display_name_is_one_recipient() {
        // A reply to "Doe, Jane" fills the field with her quoted name; it has
        // to come back as her, not as "Doe" and a broken "Jane <…>".
        let original = vec![
            cosmic_pim_mail::Mailbox {
                name: Some("Doe, Jane".into()),
                address: "jane@example.com".into(),
            },
            cosmic_pim_mail::Mailbox {
                name: None,
                address: "bob@example.net".into(),
            },
        ];
        let shown = join(&original);
        assert_eq!(shown, r#""Doe, Jane" <jane@example.com>, bob@example.net"#);
        assert_eq!(parse_addresses(&shown), original);
    }

    #[test]
    fn address_fields_round_trip_through_the_composer() {
        // What is shown in the field has to parse back to what it came from,
        // or opening a reply and pressing send changes the recipients.
        let original = parse_addresses("Ada <ada@example.com>, bob@example.net");
        assert_eq!(parse_addresses(&join(&original)), original);
    }

    #[test]
    fn a_keystroke_cannot_act_on_a_window_it_was_not_typed_in() {
        use crate::actions::Surface;

        // The whole reason a composer has a window of its own: `e` typed into
        // one is a letter, and must not archive whatever the list has
        // selected two windows away.
        assert!(!Action::Archive.allowed_in(Surface::Writing));
        assert!(!Action::Delete.allowed_in(Surface::Writing));
        assert!(!Action::Next.allowed_in(Surface::Writing));
        assert!(!Action::Search.allowed_in(Surface::Writing));
        // What a composer is for still works there.
        assert!(Action::Send.allowed_in(Surface::Writing));
        assert!(Action::Undo.allowed_in(Surface::Writing));
        assert!(Action::Escape.allowed_in(Surface::Writing));

        // A detached message can be filed from where it is being read.
        assert!(Action::Archive.allowed_in(Surface::Reading));
        assert!(Action::Reply.allowed_in(Surface::Reading));
        assert!(Action::ToggleFlagged.allowed_in(Surface::Reading));
        // But it has no list, so nothing that walks one belongs to it.
        assert!(!Action::Next.allowed_in(Surface::Reading));
        assert!(!Action::Previous.allowed_in(Surface::Reading));
        assert!(!Action::GoInbox.allowed_in(Surface::Reading));

        // The main window is still the whole application.
        for binding in crate::actions::bindings() {
            assert!(
                binding.action.allowed_in(Surface::Main),
                "{:?} became unreachable from the main window",
                binding.action
            );
        }
    }

    #[test]
    fn a_window_is_named_after_what_it_holds() {
        assert_eq!(compose_title("  Plan  "), "Plan");
        assert_eq!(read_title("Re: Plan"), "Re: Plan");
        // Two different absences: nothing written yet, and a message that
        // arrived without one.
        assert_ne!(compose_title(""), read_title(""));
        assert!(!compose_title("   ").is_empty());
        assert!(!read_title("").is_empty());
    }

    #[test]
    fn a_composer_reports_the_same_problem_the_send_would_fail_with() {
        let me = cosmic_pim_mail::Mailbox {
            name: Some("Me".into()),
            address: "me@example.com".into(),
        };
        let mut composer = Composer::new(
            scope_of("a", Path::new("/nonexistent")),
            cosmic_pim_mail::Draft::new(me),
            None,
        );
        assert_eq!(composer.problem(), Some("this draft has no recipients"));

        composer.to = "not-an-address".into();
        assert_eq!(
            composer.problem(),
            Some("one of the addresses is not an address")
        );

        composer.to = "ada@example.com".into();
        assert!(composer.problem().is_none());
        assert!(composer.resolved().build(false).is_ok());
    }

    #[test]
    fn a_composer_opened_as_a_reply_carries_the_threading_and_the_recipients() {
        let me = cosmic_pim_mail::Mailbox {
            name: Some("Me".into()),
            address: "me@example.com".into(),
        };
        let original = cosmic_pim_mail::Message::parse(
            b"Message-ID: <parent@x>\r\nFrom: Ada <ada@example.com>\r\nTo: me@example.com\r\nSubject: Plan\r\n\r\nbody\r\n",
        )
        .expect("parse");

        let composer = Composer::new(
            scope_of("a", Path::new("/nonexistent")),
            cosmic_pim_mail::Draft::reply(&original, me, false),
            None,
        );
        assert_eq!(composer.to, "Ada <ada@example.com>");
        assert_eq!(composer.draft.subject, "Re: Plan");
        // The field text is what gets sent, not the draft's original list.
        assert_eq!(composer.resolved().to[0].address, "ada@example.com");
    }

    /// A composer with `body` already typed into it.
    fn composing(body: &str) -> Composer {
        let me = cosmic_pim_mail::Mailbox {
            name: Some("Me".into()),
            address: "me@example.com".into(),
        };
        let mut draft = cosmic_pim_mail::Draft::new(me);
        draft.body = body.to_owned();
        draft.to = parse_addresses("ada@example.com");
        let mut composer = Composer::new(scope_of("a", Path::new("/nonexistent")), draft, None);
        composer.to = "ada@example.com".into();
        composer
    }

    /// A clock reading for a keystroke in an uninterrupted run of typing.
    ///
    /// The history groups changes that arrive within `new_group_delay` of each
    /// other, so a test that leaves every transaction unstamped gets one undo
    /// step per keystroke and proves nothing about grouping. The widget stamps
    /// the real clock; a test stamps a fixed one, so what it asserts does not
    /// depend on how fast the machine running it is.
    const TYPING: u64 = 1_000;

    /// Types `text` a character at a time, the way the editor delivers it.
    fn type_into(composer: &mut Composer, text: &str) {
        for character in text.chars() {
            let mut tr = composer.body.tr().at(TYPING);
            tr.insert_text(character.encode_utf8(&mut [0; 4]))
                .expect("a character can always be typed at the caret");
            composer.edit(nib::Action::Edit(Box::new(tr)));
        }
    }

    /// Enter, through the same keymap the widget consults — so what this
    /// exercises is the binding the user actually gets rather than a
    /// rehearsal of it.
    fn press_enter(composer: &mut Composer) {
        use nib_model::keymap::{Binding, Key, Keymap};
        let keymap = Keymap::base(composer.body.schema());
        let tr = keymap
            .handle(&composer.body, &Binding::plain(Key::Enter))
            .expect("Enter is bound");
        composer.edit(nib::Action::Edit(Box::new(tr)));
    }

    /// Puts the caret at the end of the document, where a reply is written.
    fn to_end(composer: &mut Composer) {
        let mut tr = composer.body.tr();
        tr.set_selection(nib_model::state::Selection::at_end(composer.body.doc()));
        composer.edit(nib::Action::Edit(Box::new(tr)));
    }

    #[test]
    fn enter_inside_a_quote_keeps_the_reply_quoted() {
        // The failure this guards against is silent and expensive: the rest of
        // the paragraph stops being marked as quoted, so the recipient reads
        // the sender's words as the words of whoever was being quoted.
        let mut composer = composing("> what do you think?");
        to_end(&mut composer);
        press_enter(&mut composer);
        type_into(&mut composer, "agreed");

        // Two paragraphs inside the quote, which plain text spells as a bare
        // `>` between them. The old string-level composer produced a single
        // line break because it had no notion of a paragraph; this is the
        // same reply, correctly quoted, in the spelling a recipient's client
        // will re-quote without collapsing.
        assert_eq!(composer.text(None), "> what do you think?\n>\n> agreed");
    }

    #[test]
    fn enter_twice_leaves_the_quote() {
        // The second Enter clears the empty `> ` and leaves the cursor on that
        // line rather than opening another one — the convention every editor
        // with list continuation uses for leaving a list, and the one people
        // already have in their fingers.
        let mut composer = composing("> what do you think?");
        to_end(&mut composer);
        press_enter(&mut composer);
        press_enter(&mut composer);
        type_into(&mut composer, "mine now");

        // A blank line between the quote and what follows it: the blockquote
        // ended and a paragraph began, and running the two together is what
        // makes the next client quote the reply as part of the history.
        assert_eq!(composer.text(None), "> what do you think?\n\nmine now");
    }

    #[test]
    fn undo_stops_at_the_quoted_reply_it_opened_with() {
        // The floor matters more than the step size: undoing past the body the
        // composer opened with would throw away the quoted message the user
        // never typed and cannot get back. The history is created over the
        // *quoted* document, so there is nothing below it to walk back to.
        //
        // The body is shaped the way `Draft::reply` shapes one — the space to
        // write in first, then the attribution and the quote — and the caret
        // opens in that space, which is why nothing here moves it.
        let opened = "\n\nOn Tue, Ada wrote:\n> original";
        // What the same reply is once it has been through the document: the
        // attribution and the quote are separate blocks, so a blank line falls
        // between them, and the empty paragraph the reply is written in is
        // still there at the top. Both survive a save and a reopen — the
        // leading newlines are read back as the writing space they were.
        let quoted = "\n\nOn Tue, Ada wrote:\n\n> original";
        let mut composer = composing(opened);

        type_into(&mut composer, "hello there");
        assert_eq!(
            composer.text(None),
            format!("hello there{quoted}"),
            "typing went somewhere other than the space the reply opens in"
        );

        // One step, not two. An uninterrupted run of typing is one undo event
        // — the history groups by how close together changes arrive, which is
        // the model's rule rather than this composer's, and is why the
        // word-at-a-time stepping the old snapshot history did is gone.
        assert!(composer.undo(), "the run of typing should come back off");
        assert_eq!(composer.text(None), quoted);
        assert!(!composer.undo(), "undo went past the body it opened with");
    }

    #[test]
    fn redo_puts_back_what_undo_took() {
        let mut composer = composing("");
        type_into(&mut composer, "hello");
        assert!(composer.undo());
        assert_eq!(composer.text(None), "");
        assert!(composer.redo());
        assert_eq!(composer.text(None), "hello");
        assert!(!composer.redo());
    }

    #[test]
    fn a_sent_body_is_wrapped_but_the_draft_kept_is_not() {
        let long = "word ".repeat(40);
        let composer = composing(long.trim_end());

        let saved = composer.resolved().body;
        assert_eq!(saved, long.trim_end(), "a saved draft was reformatted");

        let sent = composer.outgoing().body;
        assert!(sent.lines().count() > 1, "the body went out unwrapped");
        for line in sent.lines() {
            assert!(
                line.chars().count() <= WRAP_COLUMNS,
                "too long for text/plain: {line:?}"
            );
        }
        assert_eq!(
            sent.replace('\n', " "),
            long.trim_end(),
            "wrapping changed the words"
        );
    }

    #[test]
    fn a_malformed_directory_name_is_skipped_rather_than_guessed_at() {
        assert!(unescape_local_name("%ZZ").is_none());
        assert!(unescape_local_name("truncated%").is_none());
    }
}
