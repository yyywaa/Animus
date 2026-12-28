use super::sqlite::uploads::{Upload, UploadState};
use super::sqlite::ledger::{Package,Prepare,Preview};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use std::thread;

use tokio::sync::{broadcast, mpsc, oneshot};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::core::{
    ChannelState, EventEnvelope, MediaAttachment, PhoneState, SyncChannel, TrackedChannel,
    fold_channel, fold_phone_state,
};

use super::sqlite::{ExperienceQuery, FileChunk, InboxItem, JobHead, PeerFile, SearchHit, SqliteStore};
use super::types::{
    AppendOutcome, PendingExperienceSummary, ReencryptReport, StorageError, StoredEvent, SyncBatch,
};
use super::vault::LocalVault;

const CHANNEL_CAPACITY: usize = 256;

enum DbCommand {
    LedgerSizes { reply: oneshot::Sender<Result<Vec<(Uuid,i64)>,StorageError>> },
    AdoptLedger { package:Package,local:bool,reply:oneshot::Sender<Result<(),StorageError>> },
    PrepareLedger { request:Prepare,reply:oneshot::Sender<Result<Preview,StorageError>> },
    LedgerCutoff { cid:Uuid,reply:oneshot::Sender<Result<u64,StorageError>> },
    AppendLocal {
        event: EventEnvelope,
        reply: oneshot::Sender<Result<AppendOutcome, StorageError>>,
    },
    CommitMemory {
        events: Vec<EventEnvelope>,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    AppendLocalBatch {
        events: Vec<EventEnvelope>,
        reply: oneshot::Sender<Result<Vec<AppendOutcome>, StorageError>>,
    },
    AcceptChatInput {
        events: Vec<EventEnvelope>,
        reply: oneshot::Sender<Result<Option<Uuid>, StorageError>>,
    },
    ApplySyncBatch {
        batch: SyncBatch,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    LoadCoreState {
        character_uuid: Uuid,
        reply: oneshot::Sender<Result<crate::core::CoreState, StorageError>>,
    },
    LoadStateAndEvents {
        character_uuid: Uuid,
        reply: oneshot::Sender<Result<(crate::core::CoreState, Vec<EventEnvelope>), StorageError>>,
    },
    LoadEvents {
        character_uuid: Uuid,
        reply: oneshot::Sender<Result<Vec<EventEnvelope>, StorageError>>,
    },
    LoadForFold {
        character_id: String,
        reply: oneshot::Sender<Result<Vec<EventEnvelope>, StorageError>>,
    },
    ReencryptPendingAfterDekRotation {
        character_uuid: Uuid,
        new_dek_version: u32,
        reply: oneshot::Sender<Result<ReencryptReport, StorageError>>,
    },
    LoadExperienceStream {
        character_id: String,
        experience_id: Uuid,
        reply: oneshot::Sender<Result<Vec<EventEnvelope>, StorageError>>,
    },
    ListPending {
        channel: SyncChannel,
        character: Option<Uuid>,
        experiences: Option<Vec<Uuid>>,
        limit: usize,
        reply: oneshot::Sender<Result<Vec<StoredEvent>, StorageError>>,
    },
    ListPendingExperiences {
        reply: oneshot::Sender<Result<Vec<PendingExperienceSummary>, StorageError>>,
    },
    Usage {
        entry: Option<crate::runtime::usage::Usage>,
        reply: oneshot::Sender<Result<Vec<crate::runtime::usage::Totals>, StorageError>>,
    },
    PendingCharacters {
        channel: SyncChannel,
        experiences: Option<Vec<Uuid>>,
        reply: oneshot::Sender<Result<Vec<Uuid>, StorageError>>,
    },
    GetCursor {
        cid: Uuid,
        channel: SyncChannel,
        reply: oneshot::Sender<Result<u64, StorageError>>,
    },
    Inbox {
        reply: oneshot::Sender<Result<Vec<InboxItem>, StorageError>>,
    },
    UploadState {
        upload: Arc<Upload>,
        complete: Option<String>,
        reply: oneshot::Sender<Result<UploadState, StorageError>>,
    },
    AppendFile {
        part: FileChunk,
        reply: oneshot::Sender<Result<i64, StorageError>>,
    },
    ReceiveFile {
        sender: String,
        name: String,
        content: Vec<u8>,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    ListFiles {
        reply: oneshot::Sender<Result<Vec<PeerFile>, StorageError>>,
    },
    FilePart {
        id: i64,
        offset: i64,
        recipient: Option<String>,
        reply: oneshot::Sender<Result<Option<Vec<u8>>, StorageError>>,
    },
    DeleteFile {
        id: i64,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    SearchExperiences {
        character_uuid: Uuid,
        query: ExperienceQuery,
        reply: oneshot::Sender<Result<Vec<SearchHit>, StorageError>>,
    },
    Jobs {
        character_uuid: Uuid,
        reply: oneshot::Sender<Result<Vec<JobHead>, StorageError>>,
    },
    ChangeJob {
        event: EventEnvelope,
        reply: oneshot::Sender<Result<bool, StorageError>>,
    },
    TaskStart {
        id: String,
        character: Option<String>,
        command: String,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    TaskFinish {
        id: String,
        status: &'static str,
        code: Option<i32>,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    TaskList {
        reply: oneshot::Sender<Result<Vec<super::sqlite::TaskSummary>, StorageError>>,
    },
    BackupTo {
        dest_path: PathBuf,
        reply: oneshot::Sender<Result<(), StorageError>>,
    },
    Diagnostics {
        rates: String,
        reply: oneshot::Sender<Result<serde_json::Value, StorageError>>,
    },
    LocalMediaCandidates {
        device_id: String,
        reply: oneshot::Sender<Result<Vec<(Uuid, usize, usize, MediaAttachment)>, StorageError>>,
    },
    GetVault {
        reply: oneshot::Sender<Result<Arc<RwLock<LocalVault>>, StorageError>>,
    },
}

struct WorkerGuard {
    join: Option<thread::JoinHandle<()>>,
}

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.join.take()
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

/// Lightweight notification emitted after a local or remote event commits.
/// Consumers re-read the authoritative fold from the store when needed.
#[derive(Clone, Debug)]
pub struct StoreEventNotice {
    pub character_uuid: Uuid,
    pub event_id: Uuid,
    pub event_type: String,
    pub occurred_at: i64,
}

impl StoreEventNotice {
    fn from_envelope(event: &EventEnvelope) -> Self {
        Self {
            character_uuid: event.character_uuid,
            event_id: event.event_id,
            event_type: super::sqlite::payload_event_type(&event.payload).to_string(),
            occurred_at: event.occurred_at,
        }
    }
}

/// Async, cloneable handle to a single dedicated SQLite worker thread.
/// All operations flow FIFO through an `mpsc` queue with zero locks.
#[derive(Clone)]
pub struct StoreHandle {
    pub(crate) d1_bytes: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) media_root: Option<PathBuf>,
    pub(crate) db_key: Arc<Zeroizing<[u8; 32]>>,
    tx: mpsc::Sender<DbCommand>,
    events_tx: broadcast::Sender<StoreEventNotice>,
    _worker: Arc<WorkerGuard>,
}

impl StoreHandle {
    pub(crate) async fn ledger_sizes(&self)->Result<Vec<(Uuid,i64)>,StorageError>{
        let (reply,rx)=oneshot::channel();
        self.send(DbCommand::LedgerSizes{reply},rx).await
    }
    pub(crate) async fn adopt_ledger(&self,package:Package,local:bool)->Result<(),StorageError>{
        let (reply,rx)=oneshot::channel();
        self.send(DbCommand::AdoptLedger{package,local,reply},rx).await
    }
    pub(crate) async fn prepare_ledger(&self,request:Prepare)->Result<Preview,StorageError>{
        let (reply,rx)=oneshot::channel();
        self.send(DbCommand::PrepareLedger{request,reply},rx).await
    }
    pub(crate) async fn ledger_cutoff(&self,cid:Uuid)->Result<u64,StorageError>{
        let (reply,rx)=oneshot::channel();
        self.send(DbCommand::LedgerCutoff{cid,reply},rx).await
    }
    pub fn spawn(mut store: SqliteStore) -> Self {
        let media_root = store.media_root();
        let db_key = Arc::new(Zeroizing::new(store.db_key()));
        let (tx, mut rx) = mpsc::channel::<DbCommand>(CHANNEL_CAPACITY);
        let (events_tx, _) = broadcast::channel::<StoreEventNotice>(512);
        let events_for_worker = events_tx.clone();

        let join = thread::Builder::new()
            .name("animus-sqlite".to_string())
            .spawn(move || {
                while let Some(cmd) = rx.blocking_recv() {
                    match cmd {
                        DbCommand::LedgerSizes {reply} => {let _=reply.send(store.ledger_sizes());}
                        DbCommand::AdoptLedger{package,local,reply}=>{let _=reply.send(store.adopt_ledger(package,local));}
                        DbCommand::PrepareLedger{request,reply}=>{let _=reply.send(store.prepare_ledger(request));}
                        DbCommand::LedgerCutoff{cid,reply}=>{let _=reply.send(store.ledger_cutoff(cid));}
                        DbCommand::AppendLocal { event, reply } => {
                            let result = store.append_local(&event);
                            if let Ok(outcome) = &result
                                && *outcome != AppendOutcome::AlreadyExists
                            {
                                let _ = events_for_worker
                                    .send(StoreEventNotice::from_envelope(&event));
                            }
                            let _ = reply.send(result);
                        }
                        DbCommand::CommitMemory { events, reply } => {
                            let _ = reply.send(store.commit_memory(&events));
                        }
                        DbCommand::AppendLocalBatch { events, reply } => {
                            let result = store.append_local_batch(&events);
                            if let Ok(outcomes) = &result {
                                for (event, outcome) in events.iter().zip(outcomes) {
                                    if *outcome == AppendOutcome::AlreadyExists {
                                        continue;
                                    }
                                    let _ = events_for_worker
                                        .send(StoreEventNotice::from_envelope(event));
                                }
                            }
                            let _ = reply.send(result);
                        }
                        DbCommand::AcceptChatInput { events, reply } => {
                            let _ = reply.send(store.accept_chat_input(&events));
                        }
                        DbCommand::ApplySyncBatch { batch, reply } => {
                            let result = store.apply_sync_batch(&batch);
                            if result.is_ok() {
                                for (_, record) in &batch.remote_events {
                                    let header = &record.header;
                                    let _ = events_for_worker.send(StoreEventNotice {
                                        character_uuid: header.character_uuid,
                                        event_id: header.event_id,
                                        event_type: header.event_type.clone(),
                                        occurred_at: header.occurred_at,
                                    });
                                }
                            }
                            let _ = reply.send(result);
                        }
                        DbCommand::LoadCoreState {
                            character_uuid,
                            reply,
                        } => {
                            let _ = reply.send(store.load_core_state(character_uuid));
                        }
                        DbCommand::LoadStateAndEvents {
                            character_uuid,
                            reply,
                        } => {
                            let _ = reply.send(store.load_state_and_events(character_uuid));
                        }
                        DbCommand::LoadEvents {
                            character_uuid,
                            reply,
                        } => {
                            let _ = reply.send(store.load_events(character_uuid));
                        }
                        DbCommand::LoadForFold {
                            character_id,
                            reply,
                        } => {
                            let _ = reply.send(store.load_for_fold(&character_id));
                        }
                        DbCommand::ReencryptPendingAfterDekRotation {
                            character_uuid,
                            new_dek_version,
                            reply,
                        } => {
                            let _ = reply.send(
                                store.reencrypt_pending_after_dek_rotation(
                                    character_uuid,
                                    new_dek_version,
                                ),
                            );
                        }
                        DbCommand::LoadExperienceStream {
                            character_id,
                            experience_id,
                            reply,
                        } => {
                            let _ = reply
                                .send(store.load_experience_stream(&character_id, experience_id));
                        }
                        DbCommand::ListPending {
                            channel,
                            limit,
                            character,
                            experiences,
                            reply,
                        } => {
                            let _ = reply.send(store.pending_page(
                                channel,
                                limit,
                                character,
                                experiences.as_deref(),
                            ));
                        }
                        DbCommand::ListPendingExperiences { reply } => {
                            let _ = reply.send(store.list_pending_experiences());
                        }
                        DbCommand::Usage { entry, reply } => {
                            let _ = reply.send(store.usage(entry));
                        }
                        DbCommand::PendingCharacters {
                            channel,
                            experiences,
                            reply,
                        } => {
                            let _ = reply
                                .send(store.pending_characters(channel, experiences.as_deref()));
                        }
                        DbCommand::GetCursor { cid, channel, reply } => {
                            let _ = reply.send(store.get_cursor(cid, channel));
                        }
                        DbCommand::Inbox { reply } => {
                            let _ = reply.send(store.inbox());
                        }
                        DbCommand::UploadState { upload, complete, reply } => {
                            let _ = reply.send(store.upload_state(&upload, complete));
                        }
                        DbCommand::AppendFile { part, reply } => {
                            let _ = reply.send(store.append_file(part));
                        }
                        DbCommand::ReceiveFile {
                            sender,
                            name,
                            content,
                            reply,
                        } => {
                            let _ = reply.send(store.receive_file(&sender, &name, &content));
                        }
                        DbCommand::ListFiles { reply } => {
                            let _ = reply.send(store.files());
                        }
                        DbCommand::FilePart {
                            id,
                            offset,
                            recipient,
                            reply,
                        } => {
                            let _ = reply.send(store.file_content(id, offset, recipient));
                        }
                        DbCommand::DeleteFile { id, reply } => {
                            let _ = reply.send(store.delete_file(id));
                        }
                        DbCommand::SearchExperiences {
                            character_uuid,
                            query,
                            reply,
                        } => {
                            let _ = reply.send(store.search_experiences(character_uuid, query));
                        }
                        DbCommand::Jobs {
                            character_uuid,
                            reply,
                        } => {
                            let _ = reply.send(store.jobs(character_uuid));
                        }
                        DbCommand::ChangeJob { event, reply } => {
                            let _ = reply.send(store.change_job(&event));
                        }
                        DbCommand::TaskStart { id, character, command, reply } => {
                            let _ = reply.send(store.task_start(id, character, command));
                        }
                        DbCommand::TaskFinish { id, status, code, reply } => {
                            let _ = reply.send(store.task_finish(id, status, code));
                        }
                        DbCommand::TaskList { reply } => {
                            let _ = reply.send(store.task_list());
                        }
                        DbCommand::BackupTo { dest_path, reply } => {
                            let _ = reply.send(store.backup_to(&dest_path));
                        }
                        DbCommand::Diagnostics { rates, reply } => {
                            let _ = reply.send(store.diagnostics(&rates));
                        }
                        DbCommand::LocalMediaCandidates { device_id, reply } => {
                            let _ = reply.send(store.local_media_candidates(&device_id));
                        }
                        DbCommand::GetVault { reply } => {
                            let _ = reply.send(Ok(store.vault()));
                        }
                    }
                }
            })
            .expect("failed to spawn animus-sqlite worker thread");

        Self {
            d1_bytes: Arc::default(),
            media_root,
            db_key,
            tx,
            events_tx,
            _worker: Arc::new(WorkerGuard { join: Some(join) }),
        }
    }

    /// Subscribe to post-commit event notices for local and synced writes.
    pub fn subscribe_store_events(&self) -> broadcast::Receiver<StoreEventNotice> {
        self.events_tx.subscribe()
    }

    pub async fn append_local(&self, event: EventEnvelope) -> Result<AppendOutcome, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::AppendLocal { event, reply }, rx).await
    }

    pub async fn commit_memory(&self, events: Vec<EventEnvelope>) -> Result<bool, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::CommitMemory { events, reply }, rx)
            .await
    }

    pub async fn append_local_batch(
        &self,
        events: Vec<EventEnvelope>,
    ) -> Result<Vec<AppendOutcome>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::AppendLocalBatch { events, reply }, rx)
            .await
    }

    pub async fn accept_chat_input(&self, events: Vec<EventEnvelope>) -> Result<Option<Uuid>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::AcceptChatInput { events, reply }, rx).await
    }

    pub async fn apply_sync_batch(&self, batch: SyncBatch) -> Result<(), StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::ApplySyncBatch { batch, reply }, rx)
            .await
    }

    pub async fn load_core_state(
        &self,
        character_uuid: Uuid,
    ) -> Result<crate::core::CoreState, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::LoadCoreState {
                character_uuid,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn load_state_and_events(
        &self,
        character_uuid: Uuid,
    ) -> Result<(crate::core::CoreState, Vec<EventEnvelope>), StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::LoadStateAndEvents {
                character_uuid,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn load_events(
        &self,
        character_uuid: Uuid,
    ) -> Result<Vec<EventEnvelope>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::LoadEvents {
                character_uuid,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn load_for_fold(
        &self,
        character_id: impl Into<String>,
    ) -> Result<Vec<EventEnvelope>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::LoadForFold {
                character_id: character_id.into(),
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn reencrypt_pending_after_dek_rotation(
        &self,
        character_uuid: Uuid,
        new_dek_version: u32,
    ) -> Result<ReencryptReport, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::ReencryptPendingAfterDekRotation {
                character_uuid,
                new_dek_version,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn load_experience_stream(
        &self,
        character_id: impl Into<String>,
        experience_id: Uuid,
    ) -> Result<Vec<EventEnvelope>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::LoadExperienceStream {
                character_id: character_id.into(),
                experience_id,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn list_pending(
        &self,
        channel: SyncChannel,
        limit: usize,
    ) -> Result<Vec<StoredEvent>, StorageError> {
        self.pending_page(channel, limit, None, None).await
    }

    pub(super) async fn pending_page(
        &self,
        channel: SyncChannel,
        limit: usize,
        character: Option<Uuid>,
        experiences: Option<Vec<Uuid>>,
    ) -> Result<Vec<StoredEvent>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::ListPending {
                channel,
                limit,
                character,
                experiences,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn list_pending_experiences(
        &self,
    ) -> Result<Vec<PendingExperienceSummary>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::ListPendingExperiences { reply }, rx)
            .await
    }

    pub(super) async fn pending_characters(
        &self,
        channel: SyncChannel,
        experiences: Option<Vec<Uuid>>,
    ) -> Result<Vec<Uuid>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::PendingCharacters {
                channel,
                experiences,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn get_cursor(&self, cid: Uuid, channel: SyncChannel) -> Result<u64, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::GetCursor { cid, channel, reply }, rx).await
    }

    pub async fn inbox(&self) -> Result<Vec<InboxItem>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::Inbox { reply }, rx).await
    }

    pub(crate) async fn upload_state(
        &self, upload: Arc<Upload>, complete: Option<String>,
    ) -> Result<UploadState, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::UploadState { upload, complete, reply }, rx).await
    }

    pub async fn append_file(&self, part: FileChunk) -> Result<i64, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::AppendFile { part, reply }, rx).await
    }

    pub async fn receive_file(
        &self,
        sender: String,
        name: String,
        content: Vec<u8>,
    ) -> Result<bool, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::ReceiveFile {
                sender,
                name,
                content,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn files(&self) -> Result<Vec<PeerFile>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::ListFiles { reply }, rx).await
    }

    pub async fn file_part(
        &self,
        id: i64,
        offset: i64,
        recipient: Option<String>,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::FilePart {
                id,
                offset,
                recipient,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn delete_file(&self, id: i64) -> Result<bool, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::DeleteFile { id, reply }, rx).await
    }

    pub async fn search_experiences(
        &self,
        character_uuid: Uuid,
        query: ExperienceQuery,
    ) -> Result<Vec<SearchHit>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::SearchExperiences {
                character_uuid,
                query,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn jobs(&self, character_uuid: Uuid) -> Result<Vec<JobHead>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(
            DbCommand::Jobs {
                character_uuid,
                reply,
            },
            rx,
        )
        .await
    }

    pub async fn change_job(&self, event: EventEnvelope) -> Result<bool, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::ChangeJob { event, reply }, rx).await
    }

    pub(crate) async fn task_start(&self, id: String, character: Option<String>, command: String) -> Result<(), StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::TaskStart { id, character, command, reply }, rx).await
    }

    pub(crate) async fn task_finish(&self, id: String, status: &'static str, code: Option<i32>) -> Result<(), StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::TaskFinish { id, status, code, reply }, rx).await
    }

    pub async fn task_list(&self) -> Result<Vec<super::sqlite::TaskSummary>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::TaskList { reply }, rx).await
    }

    pub async fn usage(
        &self,
        entry: Option<crate::runtime::usage::Usage>,
    ) -> Result<Vec<crate::runtime::usage::Totals>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::Usage { entry, reply }, rx).await
    }

    pub async fn backup_to(&self, dest_path: PathBuf) -> Result<(), StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::BackupTo { dest_path, reply }, rx)
            .await
    }

    pub async fn diagnostics(&self, rates: String) -> Result<serde_json::Value, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::Diagnostics { rates, reply }, rx).await
    }

    pub async fn local_media_candidates(
        &self,
        device_id: String,
    ) -> Result<Vec<(Uuid, usize, usize, MediaAttachment)>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::LocalMediaCandidates { device_id, reply }, rx)
            .await
    }

    pub async fn load_channel_state(
        &self,
        channel_id: Uuid,
    ) -> Result<Option<ChannelState>, StorageError> {
        let events = self.load_events(channel_id).await?;
        Ok(fold_channel(channel_id, &events))
    }

    pub async fn load_phone_state(
        &self,
        owner_stream_uuid: Uuid,
    ) -> Result<PhoneState, StorageError> {
        let events = self.load_events(owner_stream_uuid).await?;
        Ok(fold_phone_state(owner_stream_uuid, &events))
    }

    pub async fn active_phone_channel_uuids(
        &self,
        owner_stream_uuids: &[Uuid],
    ) -> Result<Vec<Uuid>, StorageError> {
        let mut channels = BTreeSet::new();
        for owner_stream_uuid in owner_stream_uuids {
            let state = self.load_phone_state(*owner_stream_uuid).await?;
            channels.extend(state.tracked.keys().copied());
        }
        Ok(channels.into_iter().collect())
    }

    pub async fn vault(&self) -> Result<Arc<RwLock<LocalVault>>, StorageError> {
        let (reply, rx) = oneshot::channel();
        self.send(DbCommand::GetVault { reply }, rx).await
    }

    async fn send<T>(
        &self,
        cmd: DbCommand,
        rx: oneshot::Receiver<Result<T, StorageError>>,
    ) -> Result<T, StorageError> {
        self.tx
            .send(cmd)
            .await
            .map_err(|_| StorageError::ChannelClosed)?;
        rx.await.map_err(|_| StorageError::ChannelClosed)?
    }
}

/// Counts messages in `channel` not sent by `self_participant` that are newer
/// than the tracked `(last_read_at, last_read_event_id)` cursor.
pub fn count_unread(
    channel: &ChannelState,
    tracked: &TrackedChannel,
    self_participant: &str,
) -> usize {
    let cursor = (
        tracked.last_read_at,
        tracked.last_read_event_id.unwrap_or_else(Uuid::nil),
    );
    channel
        .messages
        .iter()
        .filter(|message| {
            message.sender != self_participant
                && (message.occurred_at, message.event_id) > cursor
        })
        .count()
}
