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

use crate::context::Ctx;
use crate::usecase::Registry;

/// メールの取り込みや、割り当てか案件の構成の変更の後に、アカウントのスレッド追従をやり直す。
///
/// 変更そのものは確定済みなので、追従の失敗は操作の失敗にしない（失敗を返すと、
/// 済んだ送信や移動をやり直させることになる）。取り残しは次の契機で追従する。
pub(crate) fn follow_threads(ctx: &Ctx, account_id: &str) {
    follow_threads_except(ctx, account_id, &[]);
}

/// `follow_threads` と同じ。ただし `except` のメールは追従させない。
pub(crate) fn follow_threads_except(ctx: &Ctx, account_id: &str, except: &[&str]) {
    let result = ctx.with_conn(|conn| {
        crate::classifier::thread_follow::follow_threads(conn, ctx.pending(), account_id, except)
    });
    if let Err(e) = result {
        eprintln!("[warn] thread follow failed for account {account_id}: {e}");
    }
}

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
