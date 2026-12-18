# メール表示状態の整合 設計書

- 対象: 表示中の案件の導出、メールの割り当て先、移動・構造変更のあとの表示の取り直し
- 関連: `2026-07-18-hierarchical-projects-design.md`（集約表示・状態整合契約）、`2026-04-13-phase2-ai-classification-design.md`（分類の承認）、`2026-07-22-embedding-map-window-design.md`（`mail-assigned` イベント）

## 1. 目的

メールの表示は `mailStore`（一覧・未分類・選択）、`projectStore`（案件一覧・選択案件）、`uiStore`（表示モード）に分かれている。サーバーの状態が変わったあとに何を取り直すかを、操作の種類ごとに1か所に決める。

## 2. 用語

- **選択案件** `selectedProjectId`（`projectStore`）: サイドバーで最後に選んだ案件。案件ビューを離れても残る（検索の「この案件内で検索」が使う）。構造変更で消えた案件を指していたら `null` にする。
- **表示中の案件**: `viewMode === "project"` のときの選択案件。それ以外は無し。`utils/viewingProject.ts` の `getViewingProjectId` / `getViewContext` で導出する。一覧の続きの取得、移動後の除去と再取得の判断はこれを使う。
- **メールの割り当て先** `Mail.assigned_project_id`: `mail_project_assignments` の JOIN で載せる注釈。分類の承認（「正しい」）はこの値で確定し、表示中の案件からは導出しない。集約表示で子案件のメールを承認しても、親へ付け替わらない。

## 3. メールが案件へ移ったとき

| 経路 | 入口 |
|---|---|
| 一括移動、埋め込みマップでの割り当て（`mail-assigned`） | `mailStore.onMailsMoved` |
| 分類の承認・修正 | `mailStore.applyAssignmentApproved` |
| 新規案件の提案の承認 | `classifyStore.approveNewProject`（未読数の取り直し） |
| 一括分類の実行中の割り当て | `classifyStore.initProgressListener`（未分類から除く） |

`onMailsMoved` は次のように反映する。

- 案件ビューで、移動先が表示中の案件の配下でない: 一覧と選択から除く。
- それ以外: 未分類から除く。INBOX と検索は割り当てに関係なくメールを出し続けるので残す。移動先が表示中の案件の配下なら一覧を取り直す。未分類ビューで開いていたメールは選択を外す。
- どの場合も未読数を取り直す。

## 4. 案件の構造が変わったとき

削除・アーカイブ・マージ・親変更のあと、呼び出し元（`ProjectTree`、`MoveProjectDialog`）が `stores/viewSync.ts` の `refreshAfterProjectStructureChange` を呼ぶ。影響範囲は計算せず、まとめて取り直す。

- 未分類一覧と未読数。削除で未分類に戻ったメール、マージで付け替わった未読が反映される。
- 開いているメール・スレッドが消えた案件を指していれば閉じる。古い割り当て先のまま承認できないようにするため。
- INBOX 表示中: 一覧を取り直す。INBOX のメールも割り当て先の注釈を持つ。
- 案件ビューで、表示中の案件が消えた場合: INBOX へ戻る。
- 案件ビューで、表示中の案件が残る場合: 一覧を取り直す。マージ先・親変更・配下の削除が反映される。

検索結果は検索した時点の内容を示すもので、取り直さない（再検索で最新になる）。

削除とアーカイブは、失敗を `projectStore` がトーストで通知して握るため、成否にかかわらず取り直す（取り直しは無害）。マージと親変更は失敗すると何も変わらないので、取り直さずダイアログを開いたままにする。取り直しの途中でアカウントや一覧が切り替わった場合は、`mailStore` の世代の照合で古い結果を捨てる。

`projectStore` の中から呼ばないのは、`mailStore` が `projectStore` を import していて循環するため。新しい案件の作成は表示に影響しないので呼ばない。
