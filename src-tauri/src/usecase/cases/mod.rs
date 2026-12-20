pub mod account;
pub mod assign;
pub mod attachment;
pub mod classification_review;
pub mod classify;
pub mod directory;
pub mod draft;
pub mod flag;
pub mod llm_settings;
pub mod mailbox;
pub mod project;
pub mod project_note;
pub mod related_project;
pub mod remote_image;
pub mod saved_search;
pub mod search;
pub mod send;
pub mod sync;

use crate::usecase::Registry;

/// 全 use case をレジストリへ登録する（lib.rs から呼ぶ単一の入口）。
pub fn register_all(registry: &mut Registry) {
    account::register_account_cases(registry);
    search::register_read_cases(registry);
    flag::register_flag_cases(registry);
    mailbox::register_mailbox_cases(registry);
    assign::register_assign_cases(registry);
    send::register_send_cases(registry);
    project::register_project_cases(registry);
    project_note::register_project_note_cases(registry);
    related_project::register_related_project_cases(registry);
    draft::register_draft_cases(registry);
    saved_search::register_saved_search_cases(registry);
    llm_settings::register_llm_settings_cases(registry);
    sync::register_sync_cases(registry);
    classify::register_classify_cases(registry);
    classification_review::register_classification_review_cases(registry);
    directory::register_directory_cases(registry);
    attachment::register_attachment_cases(registry);
    remote_image::register_remote_image_cases(registry);
}
