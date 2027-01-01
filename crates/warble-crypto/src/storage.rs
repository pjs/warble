// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Where OpenMLS keeps the state of a group.
//!
//! Reading or writing a message changes one value, the message secrets. With them stand the names and public keys of
//! everyone who was there in the last few epochs, so in a room with 200 people that is many megabytes as JSON, for every
//! message. So this value is kept in a compact format, and it is known when nothing else has changed.

use std::sync::atomic::{AtomicBool, Ordering};

use openmls_memory_storage::{MemoryStorage, MemoryStorageError};
use openmls_traits::storage::{CURRENT_VERSION as V, StorageProvider, traits};
use serde::Serialize;

use crate::mls::State;

/// The name of the message secrets. Those that OpenMLS wrote as JSON have another one.
pub const SECRETS: &[u8] = b"warble message secrets";
/// Stands before the message secrets. It isn't zero, because that is how a value begins that was cut into pieces.
const FORMAT: u8 = 1;

pub struct Storage {
    values: MemoryStorage,
    /// Whether anything but the message secrets was written since [`Storage::only_secrets`] was last asked.
    others: AtomicBool,
    /// Whether the message secrets were written since [`Storage::new_secrets`] was last asked.
    secrets: AtomicBool,
}

impl Storage {
    pub fn new(values: State) -> Self {
        let storage = MemoryStorage::default();
        *storage.values.write().expect(HELD) = values;
        Self { values: storage, others: AtomicBool::new(true), secrets: AtomicBool::new(true) }
    }

    pub fn state(&self) -> State {
        self.values.values.read().expect(HELD).clone()
    }

    /// Does something with all of it, without a copy.
    pub fn with<T>(&self, f: impl FnOnce(&State) -> T) -> T {
        f(&self.values.values.read().expect(HELD))
    }

    /// Gives back the room that was left over when the values were written.
    pub fn tidy(&self) {
        self.values.values.write().expect(HELD).values_mut().for_each(Vec::shrink_to_fit);
    }

    /// Whether only the message secrets may have changed since this was last asked.
    pub fn only_secrets(&self) -> bool {
        !self.others.swap(false, Ordering::Relaxed)
    }

    /// More may be different from what is on disk than was written here.
    pub fn touch(&self) {
        self.others.store(true, Ordering::Relaxed);
    }

    /// Whether the message secrets were written since this was last asked.
    pub fn new_secrets(&self) -> bool {
        self.secrets.swap(false, Ordering::Relaxed)
    }

    pub fn secrets(&self) -> Option<Vec<u8>> {
        self.values.values.read().expect(HELD).get(SECRETS).cloned()
    }

    fn write(&self, secrets: &impl Serialize) {
        self.secrets.store(true, Ordering::Relaxed);
        let mut values = self.values.values.write().expect(HELD);
        let old = values.remove(SECRETS);
        // It is about as long as the last time, and it goes much faster if the place for it is there already.
        let mut out = vec![0; old.map_or(0, |o| o.len()) + 4096];
        out[0] = FORMAT;
        match postcard::to_slice(secrets, &mut out[1..]).map(|b| b.len()) {
            Ok(n) => out.truncate(n + 1),
            Err(_) => out = postcard::to_extend(secrets, vec![FORMAT]).expect("plain data can always be written"),
        }
        values.insert(SECRETS.to_vec(), out);
    }
}

const HELD: &str = "nothing panicked while holding it";

type Result<T> = std::result::Result<T, MemoryStorageError>;

/// Leaves these to the storage of OpenMLS.
macro_rules! leave {
    ($first:expr; $($name:ident<$($g:ident: $is:ident),*>($($a:ident: $t:ty),*) -> $r:ty;)*) => {$(
        fn $name<$($g: traits::$is<V>),*>(&self, $($a: $t),*) -> Result<$r> {
            $first(self);
            StorageProvider::<V>::$name::<$($g),*>(&self.values, $($a),*)
        }
    )*};
}

impl StorageProvider<V> for Storage {
    type Error = MemoryStorageError;

    fn write_message_secrets<GroupId: traits::GroupId<V>, MessageSecrets: traits::MessageSecrets<V>>(
        &self,
        group_id: &GroupId,
        message_secrets: &MessageSecrets,
    ) -> Result<()> {
        if self.values.values.read().expect(HELD).get(SECRETS).is_none() {
            // They may be there as JSON, from an older version.
            self.touch();
            StorageProvider::<V>::delete_message_secrets(&self.values, group_id)?;
        }
        self.write(message_secrets);
        Ok(())
    }

    fn message_secrets<GroupId: traits::GroupId<V>, MessageSecrets: traits::MessageSecrets<V>>(
        &self,
        group_id: &GroupId,
    ) -> Result<Option<MessageSecrets>> {
        match self.secrets().as_deref() {
            Some([FORMAT, b @ ..]) => {
                postcard::from_bytes(b).map(Some).map_err(|_| MemoryStorageError::SerializationError)
            }
            Some(_) => Err(MemoryStorageError::SerializationError),
            None => StorageProvider::<V>::message_secrets(&self.values, group_id),
        }
    }

    fn delete_message_secrets<GroupId: traits::GroupId<V>>(&self, group_id: &GroupId) -> Result<()> {
        self.touch();
        self.values.values.write().expect(HELD).remove(SECRETS);
        StorageProvider::<V>::delete_message_secrets(&self.values, group_id)
    }

    leave! {
        |s: &Self| s.touch();
            write_mls_join_config<GroupId: GroupId, MlsGroupJoinConfig: MlsGroupJoinConfig>(group_id: &GroupId, config: &MlsGroupJoinConfig) -> ();
            append_own_leaf_node<GroupId: GroupId, LeafNode: LeafNode>(group_id: &GroupId, leaf_node: &LeafNode) -> ();
            queue_proposal<GroupId: GroupId, ProposalRef: ProposalRef, QueuedProposal: QueuedProposal>(group_id: &GroupId, proposal_ref: &ProposalRef, proposal: &QueuedProposal) -> ();
            write_tree<GroupId: GroupId, TreeSync: TreeSync>(group_id: &GroupId, tree: &TreeSync) -> ();
            write_interim_transcript_hash<GroupId: GroupId, InterimTranscriptHash: InterimTranscriptHash>(group_id: &GroupId, interim_transcript_hash: &InterimTranscriptHash) -> ();
            write_context<GroupId: GroupId, GroupContext: GroupContext>(group_id: &GroupId, group_context: &GroupContext) -> ();
            write_confirmation_tag<GroupId: GroupId, ConfirmationTag: ConfirmationTag>(group_id: &GroupId, confirmation_tag: &ConfirmationTag) -> ();
            write_group_state<GroupState: GroupState, GroupId: GroupId>(group_id: &GroupId, group_state: &GroupState) -> ();
            write_resumption_psk_store<GroupId: GroupId, ResumptionPskStore: ResumptionPskStore>(group_id: &GroupId, resumption_psk_store: &ResumptionPskStore) -> ();
            write_own_leaf_index<GroupId: GroupId, LeafNodeIndex: LeafNodeIndex>(group_id: &GroupId, own_leaf_index: &LeafNodeIndex) -> ();
            write_group_epoch_secrets<GroupId: GroupId, GroupEpochSecrets: GroupEpochSecrets>(group_id: &GroupId, group_epoch_secrets: &GroupEpochSecrets) -> ();
            write_signature_key_pair<SignaturePublicKey: SignaturePublicKey, SignatureKeyPair: SignatureKeyPair>(public_key: &SignaturePublicKey, signature_key_pair: &SignatureKeyPair) -> ();
            write_encryption_key_pair<EncryptionKey: EncryptionKey, HpkeKeyPair: HpkeKeyPair>(public_key: &EncryptionKey, key_pair: &HpkeKeyPair) -> ();
            write_encryption_epoch_key_pairs<GroupId: GroupId, EpochKey: EpochKey, HpkeKeyPair: HpkeKeyPair>(group_id: &GroupId, epoch: &EpochKey, leaf_index: u32, key_pairs: &[HpkeKeyPair]) -> ();
            write_key_package<HashReference: HashReference, KeyPackage: KeyPackage>(hash_ref: &HashReference, key_package: &KeyPackage) -> ();
            write_psk<PskId: PskId, PskBundle: PskBundle>(psk_id: &PskId, psk: &PskBundle) -> ();
            remove_proposal<GroupId: GroupId, ProposalRef: ProposalRef>(group_id: &GroupId, proposal_ref: &ProposalRef) -> ();
            delete_own_leaf_nodes<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_group_config<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_tree<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_confirmation_tag<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_group_state<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_context<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_interim_transcript_hash<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_all_resumption_psk_secrets<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_own_leaf_index<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_group_epoch_secrets<GroupId: GroupId>(group_id: &GroupId) -> ();
            clear_proposal_queue<GroupId: GroupId, ProposalRef: ProposalRef>(group_id: &GroupId) -> ();
            delete_signature_key_pair<SignaturePublicKey: SignaturePublicKey>(public_key: &SignaturePublicKey) -> ();
            delete_encryption_key_pair<EncryptionKey: EncryptionKey>(public_key: &EncryptionKey) -> ();
            delete_encryption_epoch_key_pairs<GroupId: GroupId, EpochKey: EpochKey>(group_id: &GroupId, epoch: &EpochKey, leaf_index: u32) -> ();
            delete_all_encryption_epoch_key_pairs<GroupId: GroupId>(group_id: &GroupId) -> ();
            delete_key_package<KeyPackageRef: HashReference>(hash_ref: &KeyPackageRef) -> ();
            delete_psk<PskKey: PskId>(psk_id: &PskKey) -> ();
    }

    leave! {
        |_: &Self| ();
            mls_group_join_config<GroupId: GroupId, MlsGroupJoinConfig: MlsGroupJoinConfig>(group_id: &GroupId) -> Option<MlsGroupJoinConfig>;
            own_leaf_nodes<GroupId: GroupId, LeafNode: LeafNode>(group_id: &GroupId) -> Vec<LeafNode>;
            queued_proposal_refs<GroupId: GroupId, ProposalRef: ProposalRef>(group_id: &GroupId) -> Vec<ProposalRef>;
            queued_proposals<GroupId: GroupId, ProposalRef: ProposalRef, QueuedProposal: QueuedProposal>(group_id: &GroupId) -> Vec<(ProposalRef, QueuedProposal)>;
            tree<GroupId: GroupId, TreeSync: TreeSync>(group_id: &GroupId) -> Option<TreeSync>;
            group_context<GroupId: GroupId, GroupContext: GroupContext>(group_id: &GroupId) -> Option<GroupContext>;
            interim_transcript_hash<GroupId: GroupId, InterimTranscriptHash: InterimTranscriptHash>(group_id: &GroupId) -> Option<InterimTranscriptHash>;
            confirmation_tag<GroupId: GroupId, ConfirmationTag: ConfirmationTag>(group_id: &GroupId) -> Option<ConfirmationTag>;
            group_state<GroupState: GroupState, GroupId: GroupId>(group_id: &GroupId) -> Option<GroupState>;
            resumption_psk_store<GroupId: GroupId, ResumptionPskStore: ResumptionPskStore>(group_id: &GroupId) -> Option<ResumptionPskStore>;
            own_leaf_index<GroupId: GroupId, LeafNodeIndex: LeafNodeIndex>(group_id: &GroupId) -> Option<LeafNodeIndex>;
            group_epoch_secrets<GroupId: GroupId, GroupEpochSecrets: GroupEpochSecrets>(group_id: &GroupId) -> Option<GroupEpochSecrets>;
            signature_key_pair<SignaturePublicKey: SignaturePublicKey, SignatureKeyPair: SignatureKeyPair>(public_key: &SignaturePublicKey) -> Option<SignatureKeyPair>;
            encryption_key_pair<HpkeKeyPair: HpkeKeyPair, EncryptionKey: EncryptionKey>(public_key: &EncryptionKey) -> Option<HpkeKeyPair>;
            encryption_epoch_key_pairs<GroupId: GroupId, EpochKey: EpochKey, HpkeKeyPair: HpkeKeyPair>(group_id: &GroupId, epoch: &EpochKey, leaf_index: u32) -> Vec<HpkeKeyPair>;
            key_package<KeyPackageRef: HashReference, KeyPackage: KeyPackage>(hash_ref: &KeyPackageRef) -> Option<KeyPackage>;
            psk<PskBundle: PskBundle, PskId: PskId>(psk_id: &PskId) -> Option<PskBundle>;
    }
}
