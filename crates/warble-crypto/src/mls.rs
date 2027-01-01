// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Encryption groups. A room is one, a direct message is one, and so is each call.
//!
//! MLS allows more kinds of change than Warble needs, so every commit is checked against a short list before it counts:
//! adding a device, removing one, a device renewing its own keys, and a new fingerprint of the member list. A commit
//! that holds anything else is refused whole.

use std::collections::HashMap;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use openmls::prelude::tls_codec::{Deserialize as _, Serialize as _, Size as _, VLBytes};
use openmls::prelude::{
    BasicCredential, Capabilities, Ciphersuite, CredentialType, CredentialWithKey, Extension, ExtensionType,
    Extensions, GroupContext, GroupId, KeyPackage, LeafNodeIndex, LeafNodeLifetimePolicy, LeafNodeParameters, Lifetime,
    Member, MlsGroup, MlsGroupCreateConfig, MlsGroupJoinConfig, MlsMessageBodyIn, MlsMessageIn,
    PURE_CIPHERTEXT_WIRE_FORMAT_POLICY, ProcessedMessageContent, Proposal, ProposalOrRefType, ProtocolMessage,
    ProtocolVersion, RatchetTreeIn, RequiredCapabilitiesExtension, Sender, SenderRatchetConfiguration, StagedCommit,
    StagedWelcome, UnknownExtension, WireFormatPolicy,
};
use openmls_basic_credential::SignatureKeyPair;
use openmls_libcrux_crypto::CryptoProvider;
use openmls_traits::OpenMlsProvider;
use openmls_traits::types::SignatureScheme;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::hybrid::{Key, Public, Signature, Use};
use crate::storage::{SECRETS, Storage};
use crate::{Error, Hash, Result, media, pack, unpack};

const SUITE: Ciphersuite = Ciphersuite::MLS_256_MLKEM1024_AES256GCM_SHA384_MLDSA87;
/// Where the fingerprint of the member list sits in the group context. The number is from the range for private use.
const FINGERPRINT: u16 = 0xf0a7;
/// Keys of this many epochs before the current one are kept, to read messages that arrive late.
const PAST_EPOCHS: usize = 3;
/// How many messages of one sender may go missing in a row before the next can't be read any more.
const SKIP: u32 = 1_000_000;

fn failed(e: impl fmt::Debug) -> Error {
    let mut s = format!("{e:?}");
    s.truncate(200);
    Error::Group(s)
}

/// The cryptography of one group, with its state in memory. [`Group::changes`] says what to write to disk.
struct Provider {
    crypto: CryptoProvider,
    storage: Storage,
    /// How often the random generator started anew.
    #[cfg(test)]
    seeds: u32,
}

impl Provider {
    fn new(values: State) -> Self {
        let crypto = CryptoProvider::new().expect("the system's random generator works");
        Self {
            crypto,
            storage: Storage::new(values),
            #[cfg(test)]
            seeds: 0,
        }
    }

    /// Starts the random generator anew from the system's. It lives in this program's memory, so when a virtual machine goes
    /// on twice from one saved state, both would draw the same numbers from it and seal different messages under the same key
    /// and nonce. The system's own generator hears of such a start.
    fn reseed(&mut self) -> Result<()> {
        self.crypto = CryptoProvider::new().map_err(failed)?;
        #[cfg(test)]
        {
            self.seeds += 1;
        }
        Ok(())
    }
}

impl OpenMlsProvider for Provider {
    type CryptoProvider = CryptoProvider;
    type RandProvider = CryptoProvider;
    type StorageProvider = Storage;

    fn storage(&self) -> &Storage {
        &self.storage
    }
    fn crypto(&self) -> &CryptoProvider {
        &self.crypto
    }
    fn rand(&self) -> &CryptoProvider {
        &self.crypto
    }
}

/// Everything a group keeps, as keys and values for the database.
pub type State = HashMap<Vec<u8>, Vec<u8>>;

/// This device's key for encryption groups, and its own signature that says so.
#[derive(Serialize, Deserialize)]
pub struct MemberKey {
    device: Hash,
    pair: SignatureKeyPair,
    credential: Vec<u8>,
}

/// What stands beside each member of a group: which device it is, and that device's signature over the member key.
#[derive(Serialize, Deserialize)]
struct Card {
    device: Hash,
    proof: Signature,
}

/// What a device signs for its member key.
fn vouched(device: &Hash, key: &[u8]) -> Vec<u8> {
    pack(&(device, key))
}

impl MemberKey {
    pub fn new(device: Hash, key: &Key) -> Self {
        let pair = SignatureKeyPair::new(SignatureScheme::MLDSA87).expect("the system's random generator works");
        let credential = pack(&Card { device, proof: key.sign(Use::Member, &vouched(&device, pair.public())) });
        Self { device, pair, credential }
    }

    pub fn device(&self) -> Hash {
        self.device
    }

    fn credential(&self) -> CredentialWithKey {
        CredentialWithKey {
            credential: BasicCredential::new(self.credential.clone()).into(),
            signature_key: self.pair.public().into(),
        }
    }
}

impl fmt::Debug for MemberKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MemberKey({:?})", self.device)
    }
}

/// Looks up a device's public key, for checking that a member of a group is who it says.
pub trait Devices {
    fn key(&self, device: &Hash) -> Option<Public>;
}

impl<F: Fn(&Hash) -> Option<Public>> Devices for F {
    fn key(&self, device: &Hash) -> Option<Public> {
        self(device)
    }
}

fn card(credential: &openmls::prelude::Credential) -> Result<Card> {
    let c = BasicCredential::try_from(credential.clone()).map_err(|_| Error::Refused("an unknown credential"))?;
    unpack(c.identity())
}

/// Checks that the device really vouched for this member key, and says which device it is.
fn check_card(credential: &openmls::prelude::Credential, signature_key: &[u8], devices: &dyn Devices) -> Result<Hash> {
    let c = card(credential)?;
    let key = devices.key(&c.device).ok_or(Error::Refused("a device that is not on the list"))?;
    key.check(Use::Member, &vouched(&c.device, signature_key), &c.proof)?;
    Ok(c.device)
}

fn capabilities() -> Capabilities {
    Capabilities::new(
        Some(&[ProtocolVersion::Mls10]),
        Some(&[SUITE]),
        Some(&[ExtensionType::Unknown(FINGERPRINT)]),
        Some(&[]),
        Some(&[CredentialType::Basic]),
    )
}

/// Three months, and an hour before now. A computer whose clock lost the time may think that it is 1970, where there is no
/// hour before. MLS wants one in every package, but [`ANY_TIME`] says why nobody checks it.
fn lifetime() -> Lifetime {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    Lifetime::init(now.saturating_sub(60 * 60), now.saturating_add(60 * 60 * 24 * 84))
}

/// Nobody's clock decides who gets the keys. Someone whose clock is a few hours ahead of the one who lets them in could never
/// read anything otherwise. A room has a check of its own: it only takes a package that the device signed a few minutes ago, by
/// what is known of that device's clock. A call doesn't look at the age. An old package there gives nobody a key, because the
/// private half of it is gone.
const ANY_TIME: LeafNodeLifetimePolicy = LeafNodeLifetimePolicy::Skip;

/// Every device in a room has to understand the fingerprint.
fn required() -> RequiredCapabilitiesExtension {
    RequiredCapabilitiesExtension::new(&[ExtensionType::Unknown(FINGERPRINT)], &[], &[])
}

fn context(fingerprint: Option<&Hash>) -> Extensions<GroupContext> {
    match fingerprint {
        Some(f) => {
            let print = Extension::Unknown(FINGERPRINT, UnknownExtension(f.0.to_vec()));
            Extensions::from_vec(vec![Extension::RequiredCapabilities(required()), print])
                .expect("both extensions may stand in a group context")
        }
        None => Extensions::empty(),
    }
}

/// What a device hands out so that others can add it to a group. The private half stays in the [`Ticket`].
#[derive(Clone)]
pub struct Ticket {
    package: Vec<u8>,
    state: State,
}

impl Ticket {
    pub fn new(me: &MemberKey) -> Result<Self> {
        Self::lasting(me, lifetime())
    }

    fn lasting(me: &MemberKey, lifetime: Lifetime) -> Result<Self> {
        let p = Provider::new(State::new());
        let bundle = KeyPackage::builder()
            .leaf_node_capabilities(capabilities())
            .key_package_lifetime(lifetime)
            .build(SUITE, &p, &me.pair.signer(&p.crypto), me.credential())
            .map_err(failed)?;
        let package = openmls::prelude::MlsMessageOut::from(bundle.key_package().clone());
        let state = p.storage.state();
        Ok(Self { package: package.to_bytes().map_err(failed)?, state })
    }

    /// The public part.
    pub fn package(&self) -> &[u8] {
        &self.package
    }
}

impl fmt::Debug for Ticket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Ticket")
    }
}

/// Which device a package is for, once it checks out.
pub fn package_device(package: &[u8], devices: &dyn Devices) -> Result<Hash> {
    let p = read_package(package)?;
    let leaf = p.leaf_node();
    check_card(leaf.credential(), leaf.signature_key().as_slice(), devices)
}

/// Which device a package says it is for, before anything is known about that device.
pub fn package_claim(package: &[u8]) -> Result<Hash> {
    card(read_package(package)?.leaf_node().credential()).map(|c| c.device)
}

fn read_package(package: &[u8]) -> Result<KeyPackage> {
    let m = MlsMessageIn::tls_deserialize_exact(package).map_err(|_| Error::Damaged)?;
    let MlsMessageBodyIn::KeyPackage(p) = m.extract() else { return Err(Error::Damaged) };
    let crypto = CryptoProvider::new().map_err(failed)?;
    let p = p.validate_with_lifetime_policy(&crypto, ProtocolVersion::Mls10, ANY_TIME).map_err(failed)?;
    if p.ciphersuite() != SUITE {
        return Err(Error::Refused("another cipher suite"));
    }
    Ok(p)
}

/// What a commit asks for, once it has passed the short list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Change {
    /// The device that made it.
    pub by: Hash,
    pub adds: Vec<Hash>,
    pub removes: Vec<Hash>,
    /// The fingerprint of the member list after this change.
    pub fingerprint: Option<Hash>,
}

/// A change this device made itself.
pub struct Made {
    /// For everyone in the group.
    pub commit: Vec<u8>,
    /// For the devices it adds.
    pub welcome: Option<Vec<u8>>,
}

/// What a message turned out to be.
#[derive(Debug)]
pub struct Message {
    pub from: Hash,
    pub about: Vec<u8>,
    pub text: Vec<u8>,
}

/// A commit that was read and passed the short list, but doesn't count yet.
pub struct Staged {
    commit: Box<StagedCommit>,
    pub change: Change,
}

/// What is about to be on disk.
enum Next {
    All(Prints),
    /// Nothing but the message secrets has changed.
    Secrets,
}

/// Enough to tell whether a value is still the same. The values of a big room take megabytes, so they aren't kept twice.
/// For the message secrets there is `None` once they change, because with each message they are others again.
type Prints = HashMap<Vec<u8>, Option<(usize, u64)>>;

pub struct Group {
    provider: Provider,
    group: MlsGroup,
    /// What is on disk.
    saved: Prints,
    /// Makes the prints. Nobody else knows its key, so nobody can come up with two values that have the same one.
    print: RandomState,
    /// What [`Group::changes`] handed out, until it is on disk as well.
    next: Option<Next>,
    epoch: Hash,
    /// Everyone in the group, each with its place, once someone has asked. It stays the same for a whole epoch.
    members: OnceLock<Vec<(u32, Hash)>>,
    let_in: Option<Hash>,
}

fn prints(by: &RandomState, state: &State) -> Prints {
    state.iter().map(|(k, v)| (k.clone(), Some((v.len(), by.hash_one(v.as_slice()))))).collect()
}

impl Group {
    /// Starts a group with only this device in it.
    pub fn create(me: &MemberKey, id: &[u8], fingerprint: Option<&Hash>) -> Result<Self> {
        // OpenMLS ends the program there.
        if SystemTime::now() < UNIX_EPOCH {
            return Err(Error::Refused("the clock of this computer is before 1970"));
        }
        let provider = Provider::new(State::new());
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            .capabilities(capabilities())
            .lifetime(lifetime())
            .wire_format_policy(wire())
            .use_ratchet_tree_extension(true)
            .max_past_epochs(PAST_EPOCHS)
            .sender_ratchet_configuration(ratchet())
            .with_group_context_extensions(context(fingerprint))
            .build();
        let signer = me.pair.signer(&provider.crypto);
        let id = GroupId::from_slice(id);
        let group = MlsGroup::new_with_group_id(&provider, &signer, &config, id, me.credential()).map_err(failed)?;
        Self::wrap(provider, group)
    }

    /// Joins the group called `id` with a welcome. `check` sees who is in the group and the fingerprint, and says whether
    /// to go in.
    pub fn join(
        id: &[u8],
        ticket: Ticket,
        welcome: &[u8],
        devices: &dyn Devices,
        check: impl FnOnce(&[Hash], Option<Hash>) -> Result<()>,
    ) -> Result<Self> {
        Self::join_with(id, ticket, welcome, None, devices, check)
    }

    /// The same with a welcome that came without the group's public keys, and with those from [`Group::tree`]. The welcome
    /// has a hash of them all, so it doesn't matter who they are from.
    pub fn join_with(
        id: &[u8],
        ticket: Ticket,
        welcome: &[u8],
        tree: Option<&[Arc<[u8]>]>,
        devices: &dyn Devices,
        check: impl FnOnce(&[Hash], Option<Hash>) -> Result<()>,
    ) -> Result<Self> {
        let provider = Provider::new(ticket.state);
        let config = MlsGroupJoinConfig::builder()
            .wire_format_policy(wire())
            .use_ratchet_tree_extension(true)
            .max_past_epochs(PAST_EPOCHS)
            .sender_ratchet_configuration(ratchet())
            .build();
        let m = MlsMessageIn::tls_deserialize_exact(welcome).map_err(|_| Error::Damaged)?;
        let MlsMessageBodyIn::Welcome(w) = m.extract() else { return Err(Error::Damaged) };
        let mut b = StagedWelcome::build_from_welcome(&provider, &config, w)
            .map_err(failed)?
            .leaf_node_lifetime_policy(ANY_TIME);
        if let Some(t) = tree {
            let all = t.iter().flat_map(|n| if n.is_empty() { &[0][..] } else { n }).copied().collect::<Vec<u8>>();
            let all = VLBytes::new(all).tls_serialize_detached().map_err(failed)?;
            b = b.with_ratchet_tree(RatchetTreeIn::tls_deserialize_exact(all).map_err(|_| Error::Damaged)?);
        }
        let staged = b.build().map_err(failed)?;
        if staged.group_context().ciphersuite() != SUITE {
            return Err(Error::Refused("another cipher suite"));
        }
        if staged.group_context().group_id().as_slice() != id {
            return Err(Error::Refused("another group"));
        }
        let members = staged
            .members()
            .map(|m| check_card(&m.credential, &m.signature_key, devices))
            .collect::<Result<Vec<_>>>()?;
        check(&members, read_context(staged.group_context().extensions())?)?;
        let by = staged.welcome_sender().map_err(failed)?;
        let by = card(by.credential())?.device;
        let group = staged.into_group(&provider).map_err(failed)?;
        Ok(Self { let_in: Some(by), ..Self::wrap(provider, group)? })
    }

    /// Opens a group from what was saved.
    pub fn load(id: &[u8], state: State) -> Result<Self> {
        let provider = Provider::new(state);
        let group = MlsGroup::load(&provider.storage, &GroupId::from_slice(id)).map_err(failed)?;
        let mut g = Self::wrap(provider, group.ok_or(Error::Damaged)?)?;
        g.saved = g.provider.storage.with(|s| prints(&g.print, s));
        Ok(g)
    }

    fn wrap(provider: Provider, group: MlsGroup) -> Result<Self> {
        let (saved, print) = (Prints::new(), RandomState::new());
        let mut g = Self {
            provider,
            group,
            saved,
            print,
            next: None,
            epoch: Hash::ZERO,
            members: OnceLock::new(),
            let_in: None,
        };
        g.epoch = g.name()?;
        Ok(g)
    }

    /// An epoch is named by a hash of its secret, so two halves of a split room never share a name.
    fn name(&self) -> Result<Hash> {
        let s = self.export("warble epoch name", b"", 48)?;
        Ok(Hash::of("warble epoch", &[&s]))
    }

    pub fn epoch(&self) -> Hash {
        self.epoch
    }

    /// The device whose welcome led this one into the group just now.
    pub fn let_in(&self) -> Option<Hash> {
        self.let_in
    }

    /// How many changes the group has been through.
    pub fn count(&self) -> u64 {
        self.group.epoch().as_u64()
    }

    pub fn is_member(&self) -> bool {
        self.group.is_active()
    }

    /// The whole state, for going back to it.
    pub fn state(&self) -> State {
        self.provider.storage.state()
    }

    /// What changed since it was last [saved](Group::saved). `None` means the key is gone. If it can't be written, the
    /// group is ahead of what is on disk, and what comes later must not be written without it. So the group takes part in
    /// nothing any more until it is loaded again.
    pub fn changes(&mut self) -> Result<Vec<(Vec<u8>, Option<Vec<u8>>)>> {
        self.sure()?;
        if self.provider.storage.only_secrets() {
            let Some(now) = self.provider.storage.secrets() else { return Ok(vec![]) };
            self.next = Some(Next::Secrets);
            let new = self.provider.storage.new_secrets();
            return Ok(if new { vec![(SECRETS.to_vec(), Some(now))] } else { vec![] });
        }
        self.provider.storage.new_secrets();
        let (now, mut out) = self.provider.storage.with(|s| {
            let now = prints(&self.print, s);
            let new = s.iter().filter(|(k, _)| self.saved.get(*k).copied().flatten() != now[*k]);
            let out: Vec<_> = new.map(|(k, v)| (k.clone(), Some(v.clone()))).collect();
            (now, out)
        });
        out.extend(self.saved.keys().filter(|k| !now.contains_key(*k)).map(|k| (k.clone(), None)));
        self.next = Some(Next::All(now));
        Ok(out)
    }

    /// Everything from [`Group::changes`] is on disk.
    pub fn saved(&mut self) {
        match self.next.take() {
            Some(Next::All(s)) => {
                self.saved = s;
                self.provider.storage.tidy();
            }
            Some(Next::Secrets) => {
                self.saved.insert(SECRETS.to_vec(), None);
            }
            None => {}
        }
    }

    /// Whether everything that was handed out is on disk.
    pub fn sure(&self) -> Result<()> {
        if self.next.is_some() { Err(Error::Unsaved) } else { Ok(()) }
    }

    /// Says what is on disk already, so that [`Group::changes`] gives the difference to it.
    pub fn assume_saved(&mut self, state: &State) {
        self.provider.storage.touch();
        self.saved = prints(&self.print, state);
    }

    /// Everyone in the group, each with its place.
    pub fn members(&self) -> &[(u32, Hash)] {
        self.members.get_or_init(|| self.group.members().filter_map(|m| Some((m.index.u32(), device(&m)?))).collect())
    }

    /// Whether someone was let in with exactly this package and hasn't changed their keys since.
    pub fn answered(&self, package: &[u8]) -> bool {
        let Ok(p) = read_package(package) else { return false };
        let Ok(key) = p.leaf_node().encryption_key().tls_serialize_detached() else { return false };
        self.group.members().any(|m| key.ends_with(&m.encryption_key))
    }

    /// This device's own place.
    pub fn me(&self) -> u32 {
        self.group.own_leaf_index().u32()
    }

    pub fn at(&self, place: u32) -> Option<Hash> {
        self.group.member(LeafNodeIndex::new(place)).and_then(|c| card(c).ok()).map(|c| c.device)
    }

    fn place(&self, device: &Hash) -> Option<LeafNodeIndex> {
        self.group.members().find(|m| self::device(m).as_ref() == Some(device)).map(|m| m.index)
    }

    pub fn fingerprint(&self) -> Option<Hash> {
        read_context(self.group.extensions()).ok().flatten()
    }

    /// Changes who is in the group. It also renews this device's own keys, which takes about as many bytes again. Nothing
    /// counts until [`Group::keep`].
    pub fn change(
        &mut self,
        me: &MemberKey,
        add: &[Vec<u8>],
        remove: &[Hash],
        fingerprint: Option<&Hash>,
    ) -> Result<Made> {
        self.change_with(me, add, remove, fingerprint, true)
    }

    /// The same, and says whether the welcome comes with the public keys of everyone in the group. They are nearly all of
    /// it. Without them, whoever it is for needs them from [`Group::tree`].
    pub fn change_with(
        &mut self,
        me: &MemberKey,
        add: &[Vec<u8>],
        remove: &[Hash],
        fingerprint: Option<&Hash>,
        whole: bool,
    ) -> Result<Made> {
        self.make(me, add, remove, fingerprint, whole, true)
    }

    /// Lets devices in and leaves this device's own keys as they are.
    pub fn let_more_in(&mut self, me: &MemberKey, add: &[Vec<u8>]) -> Result<Made> {
        self.make(me, add, &[], self.fingerprint().as_ref(), true, false)
    }

    fn make(
        &mut self,
        me: &MemberKey,
        add: &[Vec<u8>],
        remove: &[Hash],
        fingerprint: Option<&Hash>,
        whole: bool,
        renew: bool,
    ) -> Result<Made> {
        self.sure()?;
        self.drop_change()?;
        self.provider.reseed()?;
        let adds = add.iter().map(|p| read_package(p)).collect::<Result<Vec<_>>>()?;
        let removes: Vec<_> = remove.iter().filter_map(|d| self.place(d)).collect();
        let context = (fingerprint.copied() != self.fingerprint()).then(|| context(fingerprint));
        let p = &self.provider;
        // Saying anything about this device's own place renews its keys, too.
        let own = LeafNodeParameters::builder();
        let own = if renew { own.with_capabilities(capabilities()) } else { own };
        let mut b = self
            .group
            .commit_builder()
            .consume_proposal_store(false)
            .force_self_update(renew)
            .leaf_node_lifetime_policy(ANY_TIME)
            .leaf_node_parameters(own.build())
            .propose_adds(adds)
            .propose_removals(removes);
        if let Some(c) = context {
            b = b.propose_group_context_extensions(c).map_err(failed)?;
        }
        let bundle = b
            .load_psks(&p.storage)
            .map_err(failed)?
            .use_ratchet_tree_extension(whole)
            .create_group_info(true)
            .build(&p.crypto, &p.crypto, &me.pair.signer(&p.crypto), |_| true)
            .map_err(failed)?
            .stage_commit(p)
            .map_err(failed)?;
        let (commit, welcome, _) = bundle.into_messages();
        Ok(Made {
            commit: commit.to_bytes().map_err(failed)?,
            welcome: welcome.map(|w| w.to_bytes()).transpose().map_err(failed)?,
        })
    }

    /// The public keys of the group, one piece for each place in its tree. Empty places are empty.
    pub fn tree(&self) -> Result<Vec<Vec<u8>>> {
        let tree = RatchetTreeIn::from(self.group.export_ratchet_tree());
        let all = VLBytes::tls_deserialize_exact(tree.tls_serialize_detached().map_err(failed)?).map_err(failed)?;
        let (mut rest, mut nodes, mut out) = (all.as_slice(), tree.nodes(), vec![]);
        while let Some(full) = rest.first() {
            let len = 1 + if *full == 0 { 0 } else { nodes.next().ok_or(Error::Damaged)?.tls_serialized_len() };
            let (one, more) = rest.split_at_checked(len).ok_or(Error::Damaged)?;
            out.push(if *full == 0 { vec![] } else { one.to_vec() });
            rest = more;
        }
        Ok(out)
    }

    /// Makes the change from [`Group::change`] count.
    pub fn keep(&mut self) -> Result<()> {
        self.members.take();
        self.group.merge_pending_commit(&self.provider).map_err(failed)?;
        self.epoch = self.name()?;
        Ok(())
    }

    /// Forgets it instead.
    pub fn drop_change(&mut self) -> Result<()> {
        self.group.clear_pending_commit(&self.provider.storage).map_err(failed)
    }

    /// Reads someone else's commit and holds it against the short list. Nothing counts until [`Group::apply`].
    pub fn read_commit(&mut self, commit: &[u8], devices: &dyn Devices) -> Result<Staged> {
        self.sure()?;
        let m = self.protocol(commit)?;
        let m = self.group.process_message_with_lifetime_policy(&self.provider, m, ANY_TIME).map_err(failed)?;
        let Sender::Member(by) = *m.sender() else {
            return Err(Error::Refused("a change from outside the group"));
        };
        let by = self.at(by.u32()).ok_or(Error::Damaged)?;
        let ProcessedMessageContent::StagedCommitMessage(commit) = m.into_content() else {
            return Err(Error::Refused("not a commit"));
        };
        let change = self.allowed(by, &commit, devices)?;
        Ok(Staged { commit, change })
    }

    /// The short list.
    fn allowed(&self, by: Hash, commit: &StagedCommit, devices: &dyn Devices) -> Result<Change> {
        let mut c = Change { by, adds: vec![], removes: vec![], fingerprint: self.fingerprint() };
        for q in commit.queued_proposals() {
            if q.proposal_or_ref_type() != ProposalOrRefType::Proposal {
                return Err(Error::Refused("a proposal that was sent apart"));
            }
            match q.proposal() {
                Proposal::Add(a) => {
                    let leaf = a.key_package().leaf_node();
                    c.adds.push(check_card(leaf.credential(), leaf.signature_key().as_slice(), devices)?);
                }
                Proposal::Remove(r) => {
                    let gone = self.at(r.removed().u32()).ok_or(Error::Refused("nobody to remove"))?;
                    c.removes.push(gone);
                }
                Proposal::GroupContextExtensions(e) => {
                    c.fingerprint = read_context(e.extensions())?;
                    if c.fingerprint.is_none() || self.fingerprint().is_none() {
                        return Err(Error::Refused("new group settings"));
                    }
                }
                _ => return Err(Error::Refused("a kind of change Warble does not use")),
            }
        }
        if let Some(leaf) = commit.update_path_leaf_node() {
            let device = check_card(leaf.credential(), leaf.signature_key().as_slice(), devices)?;
            if device != by {
                return Err(Error::Refused("a device that turns into another"));
            }
        }
        if c.adds.contains(&by) {
            return Err(Error::Refused("a device adding itself"));
        }
        Ok(c)
    }

    pub fn apply(&mut self, staged: Staged) -> Result<()> {
        self.members.take();
        self.drop_change()?;
        self.group.merge_staged_commit(&self.provider, *staged.commit).map_err(failed)?;
        if self.is_member() {
            self.epoch = self.name()?;
        }
        Ok(())
    }

    /// Encrypts a message for everyone in the group. `about` goes along readable but can't be changed.
    pub fn seal(&mut self, me: &MemberKey, about: &[u8], text: &[u8]) -> Result<Vec<u8>> {
        self.sure()?;
        self.provider.reseed()?;
        let p = &self.provider;
        self.group.set_aad(about.to_vec());
        let m = self.group.create_message(p, &me.pair.signer(&p.crypto), text).map_err(failed)?;
        m.to_bytes().map_err(failed)
    }

    pub fn open(&mut self, message: &[u8]) -> Result<Message> {
        self.sure()?;
        let m = self.protocol(message)?;
        let m = self.group.process_message(&self.provider, m).map_err(failed)?;
        let from = card(m.credential())?.device;
        let about = m.aad().to_vec();
        match m.into_content() {
            ProcessedMessageContent::ApplicationMessage(a) => Ok(Message { from, about, text: a.into_bytes() }),
            _ => Err(Error::Refused("not a message")),
        }
    }

    fn protocol(&self, message: &[u8]) -> Result<ProtocolMessage> {
        let m = MlsMessageIn::tls_deserialize_exact(message).map_err(|_| Error::Damaged)?;
        let m = m.try_into_protocol_message().map_err(|_| Error::Damaged)?;
        if m.group_id() != self.group.group_id() {
            return Err(Error::OtherEpoch);
        }
        Ok(m)
    }

    /// A secret everyone in this epoch can work out, and nobody else.
    pub fn export(&self, label: &str, about: &[u8], len: usize) -> Result<Zeroizing<Vec<u8>>> {
        self.group
            .export_secret(&self.provider.crypto, label, about, len)
            .map(|s| Zeroizing::new(s.as_slice().to_vec()))
            .map_err(failed)
    }

    pub fn secret(&self, label: &str, about: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
        let s = self.export(label, about, 32)?;
        Ok(Zeroizing::new(s.as_slice().try_into().map_err(|_| Error::Damaged)?))
    }

    /// The key that voice and screen shares start from, for a call's group.
    pub fn media(&self) -> Result<media::Base> {
        Ok(media::Base { epoch: self.count(), key: self.secret(media::LABEL, b"")? })
    }

    /// The value the room code is made from.
    pub fn authenticator(&self) -> Vec<u8> {
        self.group.epoch_authenticator().as_slice().to_vec()
    }
}

fn wire() -> WireFormatPolicy {
    PURE_CIPHERTEXT_WIRE_FORMAT_POLICY
}

fn ratchet() -> SenderRatchetConfiguration {
    SenderRatchetConfiguration::new(256, SKIP)
}

fn device(m: &Member) -> Option<Hash> {
    card(&m.credential).ok().map(|c| c.device)
}

/// A group context may hold the fingerprint and nothing else.
fn read_context(e: &Extensions<GroupContext>) -> Result<Option<Hash>> {
    let mut found = None;
    for e in e.iter() {
        match e {
            Extension::Unknown(FINGERPRINT, UnknownExtension(b)) if found.is_none() => {
                found = Some(Hash(b.as_slice().try_into().map_err(|_| Error::Damaged)?));
            }
            Extension::RequiredCapabilities(r) if *r == required() => {}
            _ => return Err(Error::Refused("new group settings")),
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use openmls::prelude::{MlsMessageOut, PreSharedKeyId, PreSharedKeyProposal, Psk, ReInitProposal};
    use openmls::schedule::psk::ExternalPsk;

    use super::*;
    use crate::hybrid::Seed;
    use crate::identity::{device_id, key_print};

    struct Pc {
        id: Hash,
        public: Public,
        key: MemberKey,
    }

    fn pc(n: u8) -> Pc {
        let k = Key::from_seed(&Seed([n; 32]));
        let id = device_id(&Hash::ZERO, &key_print(k.public()));
        Pc { id, public: k.public().clone(), key: MemberKey::new(id, &k) }
    }

    fn pcs<const N: usize>() -> ([Pc; N], impl Fn(&Hash) -> Option<Public>) {
        let all: [Pc; N] = core::array::from_fn(|i| pc(i as u8 + 1));
        let keys: HashMap<Hash, Public> = all.iter().map(|p| (p.id, p.public.clone())).collect();
        (all, move |d: &Hash| keys.get(d).cloned())
    }

    fn list(n: u8) -> Hash {
        Hash([n; 48])
    }

    /// Adds `new` to a group through `from`, and gives the new device's group and the commit for the others.
    fn add(from: &mut Group, by: &Pc, new: &Pc, print: Hash, devices: &dyn Devices) -> (Group, Vec<u8>) {
        let t = Ticket::new(&new.key).unwrap();
        assert_eq!(package_device(t.package(), devices), Ok(new.id));
        let made = from.change(&by.key, &[t.package().to_vec()], &[], Some(&print)).unwrap();
        from.keep().unwrap();
        let g = Group::join(b"room", t, &made.welcome.unwrap(), devices, |who, f| {
            assert!(who.contains(&new.id) && who.contains(&by.id));
            assert_eq!(f, Some(print));
            Ok(())
        });
        (g.unwrap(), made.commit)
    }

    /// See [`Provider::reseed`].
    #[test]
    fn each_seal_and_each_change_starts_the_random_generator_anew() {
        let ([a], _) = pcs();
        let mut g = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        for i in 0..3 {
            let was = g.provider.seeds;
            g.seal(&a.key, b"", b"hello").unwrap();
            assert_eq!(g.provider.seeds, was + 1);
            g.change(&a.key, &[], &[], Some(&list(i + 2))).unwrap();
            assert_eq!(g.provider.seeds, was + 2);
            g.keep().unwrap();
        }
    }

    #[test]
    fn a_room_of_three() {
        let ([a, b, c], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        assert_eq!((ga.epoch(), ga.authenticator()), (gb.epoch(), gb.authenticator()));

        let (mut gc, commit) = add(&mut gb, &b, &c, list(3), &devices);
        let staged = ga.read_commit(&commit, &devices).unwrap();
        let want = Change { by: b.id, adds: vec![c.id], removes: vec![], fingerprint: Some(list(3)) };
        assert_eq!(staged.change, want);
        ga.apply(staged).unwrap();
        assert_eq!(ga.epoch(), gc.epoch());

        let m = gc.seal(&c.key, b"about", b"hello").unwrap();
        for g in [&mut ga, &mut gb] {
            let m = g.open(&m).unwrap();
            assert_eq!((m.from, m.about.as_slice(), m.text.as_slice()), (c.id, &b"about"[..], &b"hello"[..]));
        }
        assert_eq!(ga.secret("x", b"").unwrap(), gc.secret("x", b"").unwrap());

        // B is removed, and can't read what comes after.
        let made = ga.change(&a.key, &[], &[b.id], Some(&list(4))).unwrap();
        ga.keep().unwrap();
        let staged = gc.read_commit(&made.commit, &devices).unwrap();
        assert_eq!(staged.change.removes, [b.id]);
        gc.apply(staged).unwrap();
        let staged = gb.read_commit(&made.commit, &devices).unwrap();
        gb.apply(staged).unwrap();
        assert!(!gb.is_member());
        let m = ga.seal(&a.key, b"", b"secret").unwrap();
        assert_eq!(gc.open(&m).unwrap().text, b"secret");
        assert!(gb.open(&m).is_err());
    }

    /// Someone copied B's keys. They can follow as long as only the others change theirs, and no longer once B does.
    #[test]
    fn stolen_keys_are_worth_nothing_after_new_ones() {
        let ([a, b], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        let mut stolen = Group::load(b"room", gb.state()).unwrap();
        let made = ga.change(&a.key, &[], &[], Some(&list(2))).unwrap();
        ga.keep().unwrap();
        for g in [&mut gb, &mut stolen] {
            let staged = g.read_commit(&made.commit, &devices).unwrap();
            g.apply(staged).unwrap();
        }
        let m = ga.seal(&a.key, b"", b"one").unwrap();
        assert_eq!(stolen.open(&m).unwrap().text, b"one");
        let made = gb.change(&b.key, &[], &[], Some(&list(2))).unwrap();
        gb.keep().unwrap();
        let staged = ga.read_commit(&made.commit, &devices).unwrap();
        ga.apply(staged).unwrap();
        assert!(stolen.read_commit(&made.commit, &devices).is_err());
        let m = ga.seal(&a.key, b"", b"two").unwrap();
        assert_eq!(gb.open(&m).unwrap().text, b"two");
        assert!(stolen.open(&m).is_err());
    }

    /// In a call, those who come in are most of what changes, and nobody is to wait for them.
    #[test]
    fn letting_in_is_small_and_taking_out_still_works() {
        let (all, devices): ([Pc; 11], _) = pcs();
        let mut groups = vec![Group::create(&all[0].key, b"room", None).unwrap()];
        for (i, new) in all.iter().enumerate().skip(1) {
            let t = Ticket::new(&new.key).unwrap();
            let by = i / 2;
            let made = groups[by].let_more_in(&all[by].key, &[t.package().to_vec()]).unwrap();
            groups[by].keep().unwrap();
            assert!(made.commit.len() < t.package().len() + 6000, "{}", made.commit.len());
            for (_, g) in groups.iter_mut().enumerate().filter(|(n, _)| *n != by) {
                let staged = g.read_commit(&made.commit, &devices).unwrap();
                assert_eq!((staged.change.by, staged.change.adds.as_slice()), (all[by].id, &[new.id][..]));
                g.apply(staged).unwrap();
            }
            groups.push(Group::join(b"room", t, &made.welcome.unwrap(), &devices, |_, _| Ok(())).unwrap());
        }
        // Whoever goes can't read what comes after, though nobody's keys were renewed until now.
        let made = groups[3].change(&all[3].key, &[], &[all[7].id], None).unwrap();
        println!("the change that takes one of eleven out has {} bytes", made.commit.len());
        groups[3].keep().unwrap();
        for (_, g) in groups.iter_mut().enumerate().filter(|(n, _)| *n != 3) {
            let staged = g.read_commit(&made.commit, &devices).unwrap();
            g.apply(staged).unwrap();
        }
        let m = groups[3].seal(&all[3].key, b"", b"secret").unwrap();
        for (i, g) in groups.iter_mut().enumerate().filter(|(n, _)| *n != 3) {
            assert_eq!(g.open(&m).is_ok(), i != 7, "{i}");
        }
    }

    #[test]
    fn the_clock_does_not_keep_anyone_out() {
        let ([a, b, c, d], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let now = lifetime().not_before() + 60 * 60;
        let year = 60 * 60 * 24 * 365;
        // Three hours ahead, two years ahead and two years behind.
        for (n, (who, from)) in
            [(&b, now + 60 * 60 * 3), (&c, now + 2 * year), (&d, now - 2 * year)].into_iter().enumerate()
        {
            let print = list(n as u8 + 2);
            let t = Ticket::lasting(&who.key, Lifetime::init(from, from + 60 * 60 * 24 * 84)).unwrap();
            assert_eq!(package_device(t.package(), &devices).unwrap(), who.id);
            let made = ga.change(&a.key, &[t.package().to_vec()], &[], Some(&print)).unwrap();
            ga.keep().unwrap();
            let g = Group::join(b"room", t, &made.welcome.unwrap(), &devices, |_, _| Ok(())).unwrap();
            assert_eq!(g.epoch(), ga.epoch());
        }
    }

    #[test]
    fn a_group_comes_back_from_disk() {
        let ([a, b], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        let mut disk = State::new();
        let mut write = |g: &mut Group| {
            for (k, v) in g.changes().unwrap() {
                match v {
                    Some(v) => disk.insert(k, v),
                    None => disk.remove(&k),
                };
            }
            g.saved();
            disk.clone()
        };
        write(&mut gb);
        let m = ga.seal(&a.key, b"", b"one").unwrap();
        gb.open(&m).unwrap();
        let state = write(&mut gb);
        assert!(gb.changes().unwrap().is_empty());
        // Nobody said that this was written, so it does nothing more.
        assert!(gb.changes().is_err() && gb.seal(&b.key, b"", b"no").is_err());
        let mut gb = Group::load(b"room", state).unwrap();
        assert!(gb.open(&m).is_err(), "a message opens once");
        let m = ga.seal(&a.key, b"", b"two").unwrap();
        assert_eq!(gb.open(&m).unwrap().text, b"two");
        assert_eq!(gb.epoch(), ga.epoch());
    }

    /// Everything else is only written when the keys change, however big the room is.
    #[test]
    fn a_message_changes_one_value() {
        let ([a, b], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        for g in [&mut ga, &mut gb] {
            assert!(g.changes().unwrap().len() > 1);
            g.saved();
        }
        let m = ga.seal(&a.key, b"", b"one").unwrap();
        gb.open(&m).unwrap();
        for g in [&mut ga, &mut gb] {
            let changes = g.changes().unwrap();
            assert!(matches!(&changes[..], [(k, Some(_))] if k == SECRETS));
            g.saved();
            let there: HashSet<Vec<u8>> = g.state().into_keys().collect();
            assert_eq!(g.saved.keys().cloned().collect::<HashSet<_>>(), there);
        }
    }

    /// The message secrets were kept as JSON at first, by OpenMLS itself.
    #[test]
    fn a_group_from_an_older_version_goes_on() {
        struct Old(CryptoProvider, openmls_memory_storage::MemoryStorage);
        impl OpenMlsProvider for Old {
            type CryptoProvider = CryptoProvider;
            type RandProvider = CryptoProvider;
            type StorageProvider = openmls_memory_storage::MemoryStorage;
            fn storage(&self) -> &Self::StorageProvider {
                &self.1
            }
            fn crypto(&self) -> &CryptoProvider {
                &self.0
            }
            fn rand(&self) -> &CryptoProvider {
                &self.0
            }
        }
        let ([a, b], devices) = pcs();
        let old = Old(CryptoProvider::new().unwrap(), Default::default());
        let config = MlsGroupCreateConfig::builder()
            .ciphersuite(SUITE)
            .capabilities(capabilities())
            .lifetime(lifetime())
            .wire_format_policy(wire())
            .use_ratchet_tree_extension(true)
            .max_past_epochs(PAST_EPOCHS)
            .sender_ratchet_configuration(ratchet())
            .with_group_context_extensions(context(Some(&list(1))))
            .build();
        let (signer, id) = (a.key.pair.signer(&old.0), GroupId::from_slice(b"room"));
        MlsGroup::new_with_group_id(&old, &signer, &config, id, a.key.credential()).unwrap();
        let before = old.1.values.read().unwrap().clone();
        let mut ga = Group::load(b"room", before.clone()).unwrap();
        let sealed = ga.seal(&a.key, b"", b"alone").unwrap();
        let changes = ga.changes().unwrap();
        assert_eq!(
            changes.iter().filter(|(k, v)| before.contains_key(k) && v.is_none()).count(),
            1,
            "the JSON is gone"
        );
        ga.saved();
        let mut ga = Group::load(b"room", ga.state()).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        assert!(gb.open(&sealed).is_err());
        let m = gb.seal(&b.key, b"", b"hello").unwrap();
        assert_eq!(ga.open(&m).unwrap().text, b"hello");
    }

    #[test]
    fn two_changes_at_once_can_be_undone() {
        let ([a, b, c, d], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        let before = gb.state();
        let (gc, commit) = add(&mut ga, &a, &c, list(3), &devices);
        let (gd, _) = add(&mut gb, &b, &d, list(4), &devices);
        assert_ne!(gc.epoch(), gd.epoch());
        // B goes back and takes A's change instead of its own.
        let mut gb = Group::load(b"room", before).unwrap();
        let staged = gb.read_commit(&commit, &devices).unwrap();
        gb.apply(staged).unwrap();
        assert_eq!(gb.epoch(), ga.epoch());
    }

    #[test]
    fn late_messages_still_open() {
        let ([a, b, c], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        let late = gb.seal(&b.key, b"", b"late").unwrap();
        add(&mut ga, &a, &c, list(3), &devices);
        assert_eq!(ga.open(&late).unwrap().text, b"late");
    }

    /// Makes a commit with any proposals at all, as a changed app could.
    fn rogue(g: &mut Group, me: &Pc, proposals: Vec<Proposal>) -> std::result::Result<Vec<u8>, String> {
        let p = &g.provider;
        let bundle = g
            .group
            .commit_builder()
            .add_proposals(proposals)
            .load_psks(&p.storage)
            .map_err(|e| format!("{e:?}"))?
            .build(&p.crypto, &p.crypto, &me.key.pair.signer(&p.crypto), |_| true)
            .map_err(|e| format!("{e:?}"))?
            .stage_commit(p)
            .map_err(|e| format!("{e:?}"))?;
        Ok(bundle.into_commit().to_bytes().unwrap())
    }

    #[test]
    fn every_other_kind_of_change_is_refused() {
        let ([a, b, c], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        let mut refused = |ga: &mut Group, commit: Vec<u8>, what: &str| {
            let r = gb.read_commit(&commit, &devices);
            assert!(r.is_err(), "{what} went through");
            ga.drop_change().unwrap();
            r.err().unwrap()
        };

        // A secret mixed in from outside.
        let external = ExternalPsk::new(b"psk".to_vec());
        let id = PreSharedKeyId::new(SUITE, &ga.provider.crypto, Psk::External(external)).unwrap();
        id.store(&ga.provider, b"outside secret").unwrap();
        let psk = Proposal::PreSharedKey(Box::new(PreSharedKeyProposal::new(id)));
        let commit = rogue(&mut ga, &a, vec![psk]).unwrap();
        refused(&mut ga, commit, "a pre-shared key");

        // Starting the group over with other settings.
        let again =
            ReInitProposal::new(GroupId::from_slice(b"other"), ProtocolVersion::Mls10, SUITE, Extensions::empty());
        if let Ok(commit) = rogue(&mut ga, &a, vec![Proposal::ReInit(Box::new(again))]) {
            refused(&mut ga, commit, "starting over");
        }

        // Taking the fingerprint away.
        let bare = ga.group.commit_builder().propose_group_context_extensions(Extensions::empty()).unwrap();
        let p = &ga.provider;
        let bundle = bare
            .load_psks(&p.storage)
            .unwrap()
            .build(&p.crypto, &p.crypto, &a.key.pair.signer(&p.crypto), |_| true)
            .unwrap()
            .stage_commit(p)
            .unwrap();
        let commit = bundle.into_commit().to_bytes().unwrap();
        assert_eq!(refused(&mut ga, commit, "no fingerprint"), Error::Refused("new group settings"));

        // A device nobody on the list vouches for.
        let known = |d: &Hash| if *d == c.id { None } else { devices(d) };
        let t = Ticket::new(&c.key).unwrap();
        let made = ga.change(&a.key, &[t.package().to_vec()], &[], Some(&list(3))).unwrap();
        let r = gb.read_commit(&made.commit, &known);
        assert_eq!(r.err(), Some(Error::Refused("a device that is not on the list")));
        ga.drop_change().unwrap();
        let r = Group::join(b"room", t, &made.welcome.unwrap(), &known, |_, _| Ok(()));
        assert!(r.is_err());

        // A proposal sent on its own isn't a commit, and one is never picked up from the side.
        let p = &ga.provider;
        let signer = a.key.pair.signer(&p.crypto);
        let (m, _) = ga.group.propose_self_update(p, &signer, LeafNodeParameters::default()).unwrap();
        assert_eq!(gb.read_commit(&m.to_bytes().unwrap(), &devices).err(), Some(Error::Refused("not a commit")));
    }

    #[test]
    fn nobody_lets_themselves_in() {
        let ([a, b, c], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        let p = &ga.provider;
        let info = ga.group.export_group_info(&p.crypto, &a.key.pair.signer(&p.crypto), true).unwrap();
        let info = MlsMessageIn::tls_deserialize_exact(info.to_bytes().unwrap()).unwrap();
        let MlsMessageBodyIn::GroupInfo(info) = info.extract() else { panic!("not a group info") };
        let pc = Provider::new(State::new());
        let signer = c.key.pair.signer(&pc.crypto);
        let joined = MlsGroup::external_commit_builder()
            .with_config(ga.group.configuration().clone())
            .build_group(&pc, info, c.key.credential())
            .unwrap()
            .leaf_node_parameters(LeafNodeParameters::builder().with_capabilities(capabilities()).build())
            .load_psks(&pc.storage)
            .unwrap()
            .build(&pc.crypto, &pc.crypto, &signer, |_| true)
            .unwrap()
            .finalize(&pc)
            .unwrap();
        let commit: MlsMessageOut = joined.1.into_commit();
        let r = gb.read_commit(&commit.to_bytes().unwrap(), &devices);
        assert_eq!(r.err(), Some(Error::Refused("a change from outside the group")));
    }

    #[test]
    fn a_borrowed_card_is_noticed() {
        let ([a, b], devices) = pcs();
        // B's member key with A's card on it.
        let fake = MemberKey {
            device: a.id,
            pair: SignatureKeyPair::new(SignatureScheme::MLDSA87).unwrap(),
            credential: a.key.credential.clone(),
        };
        let t = Ticket::new(&fake).unwrap();
        assert_eq!(package_device(t.package(), &devices), Err(Error::Forged));
        assert_eq!(package_claim(t.package()), Ok(a.id));
        assert!(package_device(&b.key.credential, &devices).is_err());
    }

    /// A welcome only leads into the group that was asked for.
    #[test]
    fn a_welcome_to_another_group_is_refused() {
        let ([a, b], devices) = pcs();
        let mut ga = Group::create(&a.key, b"other", Some(&list(1))).unwrap();
        let t = Ticket::new(&b.key).unwrap();
        let made = ga.change(&a.key, &[t.package().to_vec()], &[], Some(&list(2))).unwrap();
        let r = Group::join(b"room", t, &made.welcome.unwrap(), &devices, |_, _| Ok(()));
        assert_eq!(r.err(), Some(Error::Refused("another group")));
    }

    /// A welcome can come without the public keys of the group, and they can come from anyone who is in it.
    #[test]
    fn the_tree_can_come_on_its_own() {
        let ([a, b, c, d], devices) = pcs();
        let mut ga = Group::create(&a.key, b"room", Some(&list(1))).unwrap();
        let (mut gb, _) = add(&mut ga, &a, &b, list(2), &devices);
        let (_, commit) = add(&mut ga, &a, &c, list(3), &devices);
        let staged = gb.read_commit(&commit, &devices).unwrap();
        gb.apply(staged).unwrap();
        let old: Arc<[u8]> = ga.tree().unwrap()[0].clone().into();
        let t = Ticket::new(&d.key).unwrap();
        let made = ga.change_with(&a.key, &[t.package().to_vec()], &[c.id], Some(&list(4)), false).unwrap();
        ga.keep().unwrap();
        let staged = gb.read_commit(&made.commit, &devices).unwrap();
        gb.apply(staged).unwrap();
        let (tree, welcome) = (gb.tree().unwrap(), made.welcome.unwrap());
        assert_eq!(tree, ga.tree().unwrap());
        assert!(welcome.len() < 12_000, "{}", welcome.len());
        let tree: Vec<Arc<[u8]>> = tree.into_iter().map(Arc::from).collect();
        let join = |tree| Group::join_with(b"room", t.clone(), &welcome, tree, &devices, |_, _| Ok(()));
        assert!(join(None).is_err());
        // Anything that isn't right is noticed, also if it is a key that was there before.
        let mut wrong = tree.clone();
        wrong[0] = old;
        assert!(join(Some(&wrong)).is_err());
        let mut less = tree.clone();
        less.pop();
        assert!(join(Some(&less)).is_err());
        let mut gd = join(Some(&tree)).unwrap();
        assert_eq!(gd.epoch(), ga.epoch());
        let m = gd.seal(&d.key, b"", b"hello").unwrap();
        assert_eq!(gb.open(&m).unwrap().text, b"hello");
    }
}
