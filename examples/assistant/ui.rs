//! User interface components for the AI assistant example.

use claus::conversation::Conversation;
use crossterm::event::{KeyCode, KeyModifiers};
use jiff::ZonedDateTime;
use reedline::{
    DefaultPrompt, DefaultPromptSegment, DefaultValidator, EditCommand, Emacs, Reedline,
    ReedlineEvent, Signal, default_emacs_keybindings,
};

/// Creates a new configured [`Reedline`] instance.
pub fn create_editor() -> Reedline {
    let mut keybindings = default_emacs_keybindings();

    keybindings.add_binding(KeyModifiers::NONE, KeyCode::Enter, ReedlineEvent::Enter);

    keybindings.add_binding(
        KeyModifiers::ALT,
        KeyCode::Enter,
        ReedlineEvent::Edit(vec![EditCommand::InsertNewline]),
    );

    let edit_mode = Box::new(Emacs::new(keybindings));

    Reedline::create()
        .with_edit_mode(edit_mode)
        .with_validator(Box::new(DefaultValidator))
}

/// Returns the next user input, returning `None` if the program should exit.
pub fn get_user_input(
    conversation: &Conversation,
    line_editor: &mut Reedline,
) -> reedline::Result<Option<String>> {
    let prompt = DefaultPrompt::new(
        DefaultPromptSegment::Basic(format!("[{}] You", conversation.history().len())),
        DefaultPromptSegment::Dynamic(|| {
            ZonedDateTime::now()
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        }),
    );

    while let Signal::Success(buffer) = line_editor.read_line(&prompt)? {
        let message = buffer.trim();
        if !message.is_empty() {
            return Ok(Some(message.to_owned()));
        }
    }
    Ok(None)
}
