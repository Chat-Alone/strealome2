use std::cell::RefCell;
use std::hash::{Hash, RandomState};
use std::sync::{Arc, LazyLock, RwLock};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::time::Duration;
use chrono::{DateTime, Utc};
use rand::RngCore;
use tokio::sync::{mpsc};
use dashmap::{DashMap, DashSet, Entry};

use crate::model::chat::{Signal as ChatSignal, Event as ChatEvent, Message as ChatMessage, gen_id};
use crate::service::media::{RoomCover, StreamSession, StreamSource, StreamSummary};

const ROOM_SHARE_LINK_LEN: usize = 8;
const ROOM_RELEASE_DURATION: Duration = Duration::from_secs(15);
static ROOMS: LazyLock<Rooms> = LazyLock::new(Rooms::new);
thread_local! {
    static RNG: RefCell<rand::rngs::ThreadRng> = RefCell::new(rand::thread_rng());
}

use thiserror::Error as ThisError;
use tokio::task::JoinHandle;
use crate::controller::Response;
use crate::repository::Repository;
use crate::service::user;

#[derive(Debug, ThisError)]
pub enum RoomError {
    #[error("Room not found")]
    RoomNotFound,
    #[error("Room is empty")]
    RoomEmpty,
    #[error("Room is not empty")]
    RoomNotEmpty,
    #[error("Room is released")]
    #[allow(dead_code)]
    RoomReleased,
    #[error("Room is not releasing")]
    RoomNotReleasing,
    #[error("User not in room")]
    UserNotInRoom,
    #[error("User already in room")]
    UserAlreadyInRoom,
    #[error("User already hosting")]
    UserAlreadyHosting,
    #[error("Only the host can transfer ownership")]
    NotHost,
    #[error("{0}")]
    UserError(#[from] user::UserError),
    #[error("Internal Error")]
    InternalError(String),
}

impl From<RoomError> for Response {
    fn from(e: RoomError) -> Self {
        Response::error(&e.to_string())
    }
}



#[derive(Clone, Debug)]
pub struct Room {
    link:              Arc<String>, // pk

    host_id:           Arc<AtomicI32>,
    name:              Arc<RwLock<String>>,
    users:             Arc<DashMap<i32, mpsc::Sender<Arc<ChatSignal>>>>, // user_id -> sender
    streams:           Arc<DashMap<String, StreamSession>>,
    obs_token_version: Arc<AtomicU64>,
    cover:             Arc<RwLock<Option<RoomCover>>>,
    created_at:        DateTime<Utc>,
}

impl Hash for Room {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.link.hash(state);
    }
}

impl Room {
    fn new(host_id: i32, name: String, link: String) -> Self {
        Self {
            host_id: Arc::new(AtomicI32::new(host_id)),
            link: Arc::new(link.clone()),
            name: Arc::new(RwLock::new(name)),
            users: Default::default(),
            streams: Arc::new(DashMap::new()),
            obs_token_version: Arc::new(AtomicU64::new(1)),
            cover: Arc::new(RwLock::new(None)),
            created_at: Utc::now(),
        }
    }
    
    pub fn users(&self) -> Vec<i32> {
        self.users.iter().map(|x| *x.key()).collect()
    }

    pub fn contains_user(&self, user_id: i32) -> Result<(), RoomError> {
        self.users.contains_key(&user_id).then_some(()).ok_or(RoomError::UserNotInRoom)
    }

    pub fn share_link(&self) -> String {
        self.link.as_str().to_string()
    }
    
    pub fn created_at(&self) -> DateTime<Utc> {
        self.created_at
    }

    pub fn user_len(&self) -> usize {
        self.users.len()
    }
    
    pub fn host_id(&self) -> i32 {
        self.host_id.load(Ordering::SeqCst)
    }
    
    pub async fn host_name(&self, repo: Arc<dyn Repository>) -> Result<String, RoomError> {
        let host = user::get_user_by_id(repo, self.host_id()).await?;
        Ok(host.name.clone())
    }
    
    pub fn name(&self) -> String {
        self.name.read().unwrap().clone()
    }
    
    pub fn set_name(&self, name: String) {
        *self.name.write().unwrap() = name;
    }
    
    pub fn set_host(&self, host_id: i32) {
        self.host_id.store(host_id, Ordering::SeqCst);
    }
     
    async fn join(&self, user_id: i32, tx: mpsc::Sender<Arc<ChatSignal>>) -> Result<(), RoomError> {
        match self.users.entry(user_id) {
            Entry::Vacant(entry) => {
                entry.insert(tx);
            }
            Entry::Occupied(_) => return Err(RoomError::UserAlreadyInRoom)
        }
        
        self.sync_event(user_id, ChatEvent::join(user_id, self.user_len())).await?;
        Ok(())
    }
    
    async fn leave(&self, user_id: i32) -> Result<(), RoomError> {
        match self.users.entry(user_id) {
            Entry::Occupied(entry) => {
                entry.remove();
            }
            Entry::Vacant(_) => return Err(RoomError::UserNotInRoom)
        }
        
        if let Err(e) = self.sync_event(user_id, ChatEvent::leave(user_id, self.user_len())).await {
            eprintln!("leave broadcast loss in room {}: {}", self.link, e);
        }
        Ok(())
    }
    
    pub async fn sync_signal(&self, author_id: i32, signal: ChatSignal) -> Result<(), RoomError> {
        let msg = Arc::new(signal);
        let is_chat = msg.payload().is_chat();
        
        let mut errors = vec![];
        let users: Vec<_> = self.users.iter()
            .map(|x| (*x.key(), x.value().clone()))
            .collect();
        
        for (user_id, tx) in users {
            if is_chat && user_id == author_id { continue }
            let res = tx.send(msg.clone()).await;
            if res.is_err() {
                errors.push((res.err().unwrap(), user_id));
            }
        }
        
        if !errors.is_empty() {
            return Err(RoomError::InternalError(format!("loss {}/{} packs", errors.len(), self.user_len())))
        }

        Ok(())
    }
    
    pub async fn sync_event(&self, author_id: i32, event: ChatEvent) -> Result<(), RoomError> { 
        // TODO: generate ID
        self.sync_signal(author_id, ChatSignal::event(114514, author_id, event)).await
    }

    /// Unicast a signal to a single room member without holding any `DashMap` guard across `.await`.
    #[allow(dead_code)]
    pub async fn send_to_user(&self, target_user_id: i32, signal: ChatSignal) -> Result<(), RoomError> {
        let tx = self
            .users
            .get(&target_user_id)
            .map(|entry| entry.value().clone())
            .ok_or(RoomError::UserNotInRoom)?;
        tx.send(Arc::new(signal))
            .await
            .map_err(|e| RoomError::InternalError(e.to_string()))
    }

    #[allow(dead_code)]
    pub fn streams(&self) -> &Arc<DashMap<String, StreamSession>> {
        &self.streams
    }

    pub fn has_active_streams(&self) -> bool {
        !self.streams.is_empty()
    }

    #[allow(dead_code)]
    pub fn active_stream(&self) -> Option<StreamSession> {
        self.streams.iter().next().map(|entry| entry.value().clone())
    }

    #[allow(dead_code)]
    pub fn stream_summaries(&self) -> Vec<StreamSummary> {
        self.streams.iter().map(|entry| entry.value().summary()).collect()
    }

    #[allow(dead_code)]
    pub fn obs_token_version(&self) -> u64 {
        self.obs_token_version.load(Ordering::SeqCst)
    }

    pub fn bump_obs_token_version(&self) -> u64 {
        self.obs_token_version.fetch_add(1, Ordering::SeqCst) + 1
    }

    #[allow(dead_code)]
    pub fn cover(&self) -> Option<RoomCover> {
        self.cover.read().unwrap().clone()
    }

    #[allow(dead_code)]
    pub fn set_cover(&self, cover: RoomCover) {
        *self.cover.write().unwrap() = Some(cover);
    }

    #[allow(dead_code)]
    pub fn clear_cover(&self) {
        *self.cover.write().unwrap() = None;
    }
}

impl Eq for Room {}
impl PartialEq for Room {
    fn eq(&self, other: &Self) -> bool {
        self.link == other.link
    }
}


#[derive(Clone, Debug)]
pub struct Rooms {
    rooms:            Arc<DashMap<String, Room>>, // link -> Room
    // release_timers: Arc<DashMap<String, AtomicI64>>, // link -> release_time
    release_tasks:    Arc<DashMap<String, JoinHandle<()>>>,
    hosts:            Arc<DashMap<i32, Arc<RwLock<Vec<String>>>>>, // host_id -> link(s)
    release_duration: Duration,
}

impl Rooms {
    pub fn new() -> Self {
        Self::with_release_duration(ROOM_RELEASE_DURATION)
    }

    pub fn with_release_duration(release_duration: Duration) -> Self {
        Self {
            rooms: Arc::new(DashMap::new()),
            release_tasks: Arc::new(DashMap::new()),
            hosts: Arc::new(DashMap::new()),
            release_duration,
        }
    }

    fn create(&self, host_id: i32, room_name: String) -> Room {
        let new_link = loop {
            let link = gen_rand_string(ROOM_SHARE_LINK_LEN);
            if !self.rooms.contains_key(&link) {
                break link;
            }
        };
        
        self.hosts.entry(host_id).or_default().write().unwrap().push(new_link.clone());
        
        let new_room = Room::new(host_id, room_name, new_link.clone());
        self.rooms.insert(new_link.clone(), new_room.clone());
        
        new_room
    }
    
    async fn change_host_inner(
        &self,
        room_link: &str,
        expected_host_id: Option<i32>,
        new_host_id: i32,
    ) -> Result<Option<StreamSession>, RoomError> {
        let outcome: Result<(Room, Option<StreamSession>), RoomError> = {
            match self.rooms.entry(room_link.to_string()) {
                Entry::Vacant(_) => Err(RoomError::RoomNotFound),
                Entry::Occupied(entry) => {
                    let room = entry.get();
                    let old_host_id = room.host_id.load(Ordering::SeqCst);

                    if expected_host_id.is_some_and(|exp| exp != old_host_id) {
                        Err(RoomError::NotHost)
                    } else if new_host_id == old_host_id {
                        Err(RoomError::UserAlreadyHosting)
                    } else if let Err(e) = room.contains_user(new_host_id) {
                        Err(e)
                    } else {
                        // remove old host
                        self.hosts.entry(old_host_id).and_modify(|rooms| {
                            rooms.write().unwrap().retain(|r| r != room_link);
                        });

                        // push new host
                        self.hosts.entry(new_host_id).and_modify(|rooms| {
                            let mut list = rooms.write().unwrap();
                            if !list.iter().any(|r| r == room_link) {
                                list.push(room_link.to_string());
                            }
                        }).or_insert_with(|| Arc::new(RwLock::new(vec![room_link.to_string()])));

                        room.set_host(new_host_id);
                        room.bump_obs_token_version();

                        // Drop iter guard before removing from `room.streams` to avoid shard deadlock.
                        let old_stream_id = room
                            .streams
                            .iter()
                            .find(|s| s.value().publisher_id == old_host_id)
                            .map(|s| s.key().clone());
                        let removed_stream = old_stream_id
                            .and_then(|sid| room.streams.remove(&sid).map(|(_, sess)| sess));

                        Ok((room.clone(), removed_stream))
                    }
                }
            }
        };

        let (room, removed_stream) = outcome?;
        if let Err(e) = room.sync_event(new_host_id, ChatEvent::transfer(new_host_id)).await {
            eprintln!("transfer broadcast loss in room {}: {}", room_link, e);
        }
        Ok(removed_stream)
    }

    /// return an error when:
    /// 1. room_link is not in self.rooms
    /// 2. new_host_id is not in the target room
    /// 
    /// **make sure room_link is not a ref of a Vec<String> in self.hosts**
    pub async fn change_host(&self, room_link: &str, new_host_id: i32) -> Result<Option<StreamSession>, RoomError> {
        self.change_host_inner(room_link, None, new_host_id).await
    }

    /// Atomically verify `expected_host_id` under the room lock before transferring host ownership.
    pub async fn change_host_if_host(
        &self,
        room_link: &str,
        expected_host_id: i32,
        new_host_id: i32,
    ) -> Result<Option<StreamSession>, RoomError> {
        self.change_host_inner(room_link, Some(expected_host_id), new_host_id)
            .await
    }

    /// Atomically verify `expected_host_id` under the room lock before committing a room cover.
    pub fn set_cover_if_host(
        &self,
        room_link: &str,
        expected_host_id: i32,
        cover: RoomCover,
    ) -> Result<Room, RoomError> {
        match self.rooms.entry(room_link.to_string()) {
            Entry::Vacant(_) => Err(RoomError::RoomNotFound),
            Entry::Occupied(entry) => {
                let room = entry.get();
                if room.host_id.load(Ordering::SeqCst) != expected_host_id {
                    return Err(RoomError::NotHost);
                }
                room.set_cover(cover);
                Ok(room.clone())
            }
        }
    }

    /// Atomically verify `expected_host_id` under the room lock before clearing the room cover.
    pub fn clear_cover_if_host(
        &self,
        room_link: &str,
        expected_host_id: i32,
    ) -> Result<Room, RoomError> {
        match self.rooms.entry(room_link.to_string()) {
            Entry::Vacant(_) => Err(RoomError::RoomNotFound),
            Entry::Occupied(entry) => {
                let room = entry.get();
                if room.host_id.load(Ordering::SeqCst) != expected_host_id {
                    return Err(RoomError::NotHost);
                }
                room.clear_cover();
                Ok(room.clone())
            }
        }
    }

    /// **make sure room_link is not a ref of a Vec<String> in self.hosts**
    async fn find_next_host(&self, room_link: &str) -> Result<i32, RoomError> {
        let room = self.get_room_by_link(room_link)?;
        for user_id in room.users() {
            if self.change_host(room_link, user_id).await.is_ok() {
                return Ok(user_id);
            }
        }
        
        Err(RoomError::RoomEmpty)
    }
    
    /// get room by link, if room is empty and expired, release room
    /// 
    /// **make sure room_link is not a ref from the Vec\<String\> in self.hosts**
    pub fn get_room_by_link(&self, room_link: &str) -> Result<Room, RoomError> {
        self.rooms.get(room_link)
            .map(|r| r.clone()).ok_or(RoomError::RoomNotFound)
    }

    /// Snapshot all active rooms without holding `DashMap` guards across `.await`.
    pub fn all_rooms(&self) -> Vec<Room> {
        self.rooms.iter().map(|entry| entry.value().clone()).collect()
    }
    
    fn hosted_rooms(&self, host_id: i32) -> Vec<Room> {
        let rooms = self.hosts.get(&host_id)
            .map(|r| r.read().unwrap().clone()).unwrap_or_default();
        
        rooms.into_iter()
            .filter_map(|l| self.get_room_by_link(&l).ok()).collect()
    }
    
    fn related_rooms(&self, user_id: i32) -> Vec<Room> {
        let mut ret = vec![];
        for item in self.rooms.iter() {
            if item.value().contains_user(user_id).is_ok() {
                ret.push(item.value().clone());
            }
        }
        
        ret
    }

    pub fn contains_user(&self, room_link: &str, user_id: i32) -> Result<(), RoomError> {
        self.get_room_by_link(room_link).and_then(|r| r.contains_user(user_id))
    }

    pub fn related_to(&self, user_id: i32) -> Vec<Room> {
        let mut ret: DashSet<_, RandomState> = DashSet::from_iter(self.related_rooms(user_id));
        ret.extend(self.hosted_rooms(user_id));
        ret.into_iter().collect()
    }

    pub async fn create_host_by(&self, host_id: i32, name: String) -> Room {
        let room = self.create(host_id, name);
        let _ = self.start_release_task(room.share_link()).await;
        room
    }

    fn spawn_release_task(rooms: Rooms, room_link: String, delay: Duration) -> JoinHandle<()> {
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let my_id = tokio::task::try_id();
            let removed_host_id = match rooms.rooms.entry(room_link.clone()) {
                Entry::Vacant(_) => {
                    rooms.release_tasks.remove_if(&room_link, |_k, handle| {
                        my_id.map_or(false, |id| handle.id() == id)
                    });
                    None
                }
                Entry::Occupied(entry) => {
                    // Remove our handle while still holding the `rooms` shard lock (preserving
                    // `rooms -> release_tasks` lock order) so `start_release_task` cannot observe
                    // a stale handle after the room becomes empty, and so cancelled/superseded
                    // timers never remove the room or a newer timer.
                    let still_active = rooms
                        .release_tasks
                        .remove_if(&room_link, |_k, handle| {
                            my_id.map_or(false, |id| handle.id() == id)
                        })
                        .is_some();
                    if still_active && entry.get().user_len() == 0 && !entry.get().has_active_streams() {
                        let (_, removed_room) = entry.remove_entry();
                        Some(removed_room.host_id())
                    } else {
                        None
                    }
                }
            };
            if let Some(host_id) = removed_host_id {
                if let Some(links) = rooms.hosts.get(&host_id) {
                    links.write().unwrap().retain(|r| r != &room_link);
                }
            }
        })
    }

    /// Cancel any pending empty-room release timer regardless of `user_len`.
    #[allow(dead_code)]
    pub fn cancel_release_task(&self, room_link: &str) {
        if let Some((_, handle)) = self.release_tasks.remove(room_link) {
            handle.abort();
        }
    }

    async fn start_release_task(&self, room_link: String) -> Result<(), RoomError> {
        let delay = self.release_duration;
        let _self = self.clone();

        match self.rooms.entry(room_link.clone()) {
            Entry::Vacant(_) => return Err(RoomError::RoomNotFound),
            Entry::Occupied(room) => {
                if room.get().user_len() > 0 || room.get().has_active_streams() {
                    return Err(RoomError::RoomNotEmpty);
                }

                match self.release_tasks.entry(room_link.clone()) {
                    Entry::Vacant(entry) => {
                        entry.insert(Self::spawn_release_task(_self, room_link, delay));
                    }
                    Entry::Occupied(mut entry) => {
                        if entry.get().is_finished() {
                            entry.insert(Self::spawn_release_task(_self, room_link, delay));
                        }
                    }
                }
            }
        }

        Ok(())
    }

    async fn stop_release_task(&self, room_link: String) -> Result<(), RoomError> {
        match self.rooms.entry(room_link.clone()) {
            Entry::Vacant(_) => return Err(RoomError::RoomNotFound),
            Entry::Occupied(room) => {
                if room.get().user_len() == 0 {
                    return Err(RoomError::RoomEmpty);
                }

                match self.release_tasks.entry(room_link) {
                    Entry::Vacant(_) => {
                        return Err(RoomError::RoomNotReleasing);
                    }
                    Entry::Occupied(entry) => {
                        if entry.get().is_finished() {
                            entry.remove();
                            return Err(RoomError::RoomNotReleasing);
                        }
                        entry.remove().abort();
                    }
                };
            }
        }

        Ok(())
    }

    pub async fn change_room_name(&self, room_link: &str, name: String)  -> Result<(), RoomError> {
        let room = self.get_room_by_link(room_link)?;
        room.set_name(name);
        Ok(())
    }

    pub async fn join_room(&self, room_link: &str, user_id: i32, tx: mpsc::Sender<Arc<ChatSignal>>) -> Result<(), RoomError> {
        // if let Entry::Occupied(entry) = self.rooms.entry(room_link.to_string()) {
        //     entry.get().join(user_id, tx).await?;
        // }
        let room = self.get_room_by_link(room_link)?;
        room.join(user_id, tx).await?;
        match self.stop_release_task(room_link.to_string()).await {
            Ok(_) | Err(RoomError::RoomNotReleasing) => Ok(()),
            Err(e) => Err(e),
        }
    }

    pub async fn leave_room(&self, room_link: &str, user_id: i32) -> Result<Option<StreamSession>, RoomError> {
        use RoomError::*;

        let room = self.get_room_by_link(room_link)?;
        room.leave(user_id).await?;
        let host_id = room.host_id();

        let owned_stream = room
            .streams
            .iter()
            .find(|s| s.value().publisher_id == user_id)
            .map(|s| (s.key().clone(), s.value().source));

        if host_id == user_id {
            if matches!(owned_stream, Some((_, StreamSource::Obs))) {
                // Keep host_id and active OBS stream; defer transfer/release until OBS stops.
                return Ok(None);
            }
        }

        let removed_browser_stream = match owned_stream {
            Some((sid, StreamSource::Browser)) => {
                let removed = room.streams.remove(&sid).map(|(_, sess)| sess);
                if let Some(ref stream) = removed {
                    if let Err(e) = room
                        .sync_event(
                            user_id,
                            ChatEvent::stream_ended(stream.stream_id.clone(), "host_left".to_string()),
                        )
                        .await
                    {
                        eprintln!("stream_ended broadcast loss in room {}: {}", room_link, e);
                    }
                }
                removed
            }
            _ => None,
        };

        if let Err(e) = self.start_release_task(room_link.to_string()).await {
            if !matches!(e, RoomReleased | RoomNotEmpty | RoomNotFound) {
                eprintln!("start_release_task error after leave in room {}: {}", room_link, e);
            }
        }

        if host_id == user_id {
            if let Err(e) = self.find_next_host(room_link).await {
                if !matches!(e, RoomEmpty | RoomNotFound) {
                    eprintln!("find_next_host error after leave in room {}: {}", room_link, e);
                }
            }
        }

        Ok(removed_browser_stream)
    }

    /// Re-evaluate room lifecycle after a stream stops (especially when OBS ends offline).
    #[allow(dead_code)]
    pub async fn post_stream_ended_check(&self, room_link: &str) -> Result<(), RoomError> {
        let room = self.get_room_by_link(room_link)?;
        let user_len = room.user_len();
        let has_streams = room.has_active_streams();
        let host_id = room.host_id();

        if user_len == 0 && !has_streams {
            match self.start_release_task(room_link.to_string()).await {
                Ok(_) | Err(RoomError::RoomReleased) | Err(RoomError::RoomNotEmpty) => Ok(()),
                Err(e) => Err(e),
            }
        } else if user_len > 0 && room.contains_user(host_id).is_err() {
            match self.find_next_host(room_link).await {
                Ok(_) | Err(RoomError::RoomEmpty) => Ok(()),
                Err(e) => Err(e),
            }
        } else {
            Ok(())
        }
    }

    pub async fn send_message(
        &self, author_id: i32, room_link: String, content: String
    ) -> Result<(), RoomError> {
        let room = self.get_room_by_link(&room_link)?;
        let msg = ChatMessage::text(gen_id(), author_id, content);
        room.sync_event(author_id, ChatEvent::chat(msg)).await?;
        Ok(())
    }
}


fn gen_rand_string(len: usize) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut bytes = vec![0u8; len];
    RNG.with(|rng| rng.borrow_mut().fill_bytes(&mut bytes));
    bytes.iter()
        .map(|&b| CHARS[(b % CHARS.len() as u8) as usize] as char)
        .collect()
}

#[test]
fn test() {
    let s = gen_rand_string(500);
    let mut v = s.chars().collect::<Vec<_>>();
    v.sort();
    println!("{:?}", v)
}

// #[cfg(test)]
pub mod stress_tests {
    use super::*;
    use tokio::sync::mpsc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::task;

    const CONCURRENT_USERS: usize = 500;

    // 测试并发创建房间
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn test_concurrent_room_creation_release() {
        let rooms = Rooms::new();

        let tasks: Vec<_> = (0..CONCURRENT_USERS)
            .map(|i| {
                let rooms = rooms.clone();
                task::spawn(async move {
                    let room = rooms.create_host_by(i as i32, format!("Room_{}", i)).await;
                    room
                })
            })
            .collect();


        for task in tasks {
            task.await.unwrap();
        }

        assert_eq!(rooms.rooms.len(), CONCURRENT_USERS);

        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(rooms.rooms.len(), CONCURRENT_USERS);

        let all_rooms = rooms.rooms.iter()
            .map(|i| (i.value().host_id(), i.value().share_link())).collect::<Vec<_>>();
        for (host, link) in all_rooms {
            let (tx, mut rx) = mpsc::channel(32);
            tokio::spawn(async move {
                while rx.recv().await.is_some() {

                }
            });
            rooms.join_room(&link, host, tx).await.unwrap();
        }


        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(rooms.rooms.len(), CONCURRENT_USERS);

        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(rooms.rooms.len(), CONCURRENT_USERS);
    }

    // 测试并发加入房间
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    pub async fn test_concurrent_join() {
        let rooms = Rooms::new();

        let room = rooms.create_host_by(0, "StressRoom".to_string()).await;
        let room_link = room.share_link();
         
        let join_tasks: Vec<_> = (0..CONCURRENT_USERS)
            .map(|i| {
                let rooms = rooms.clone();
                let room = room_link.clone();
                let (tx, mut rx) = mpsc::channel(32);
                task::spawn(async move {
                    while rx.recv().await.is_some() {}
                });
                task::spawn(async move {
                    rooms.join_room(&room, i as i32, tx).await.unwrap()
                })
            })
            .collect();
        
        for task in join_tasks {
            task.await.unwrap();
        }

        for i in 0..CONCURRENT_USERS {
            rooms.leave_room(&room_link, i as i32).await.unwrap();
        }

        assert_eq!(room.user_len(), 0);
        // assert_eq!(msg_cnt.load(Ordering::SeqCst), (CONCURRENT_USERS-1) * (CONCURRENT_USERS));
    }

    // 测试并发加入/离开房间
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    pub async fn test_concurrent_join_leave() {
        let rooms = Rooms::new();

        let room = rooms.create_host_by(1, "StressRoom".to_string()).await;
        
        let err_cnt = Arc::new(AtomicUsize::new(0));

        let (tx, mut rx) = mpsc::channel::<Arc<ChatSignal>>(128);
        task::spawn(async move {
            let mut ret = vec![];
            while let Some(msg) = rx.recv().await {
                let author = msg.author();
                ret.push(author);
            }
            println!("Received messages from: {:?}", ret);
        });
        room.join(1, tx).await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        
        let join_tasks: Vec<_> = (2..CONCURRENT_USERS)
            .map(|i| {
                let room = room.clone();
                let (tx, mut rx) = mpsc::channel(128);
                let err_cnt = err_cnt.clone();
                task::spawn(async move {
                    while let Some(msg) = rx.recv().await {
                        
                    }
                });
                task::spawn(async move {
                    if let Err(e) = room.join(i as i32, tx).await {
                        println!("Error joining room: {:?}", e);
                        err_cnt.fetch_add(1, Ordering::SeqCst);
                    }
                    if let Err(e) = room.leave(i as i32).await {
                        println!("Error leaving room: {:?}", e);
                        err_cnt.fetch_add(1, Ordering::SeqCst);
                    }
                })
            })
            .collect();

        for task in join_tasks {
            task.await.unwrap();
        }

        println!("{:?}", room);

        tokio::time::sleep(Duration::from_secs(1)).await;
        room.leave(1).await.unwrap();

        println!("Error count: {} out of {}", err_cnt.load(Ordering::SeqCst), CONCURRENT_USERS);

        assert_eq!(room.user_len(), 0);
        
        tokio::time::sleep(Duration::from_secs(8)).await;
        println!("Rooms: {:?}", rooms.rooms);
        assert_eq!(rooms.rooms.len(), 1);

        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(rooms.rooms.len(), 0);
        // assert!(room.users().is_empty());
    }

    // 测试主持人更换压力
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    pub async fn test_host_transfer_stress() {
        use crate::model::chat::{Payload, Event};

        let rooms = Rooms::new();

        let room = rooms.create_host_by(0, "HostTransferRoom".to_string()).await;
        let share_link = room.share_link();

        // 先加入多个用户
        let join_tasks: Vec<_> = (0..CONCURRENT_USERS)
            .map(|i| {
                let room = share_link.clone();
                let rooms = rooms.clone();
                let (tx, mut rx) = mpsc::channel::<Arc<ChatSignal>>(32);
                task::spawn(async move {
                    while let Some(_s) = rx.recv().await {
                        // println!("Received signal: {:?}", s);
                        // if let Payload::Event(ev) = s.payload() {
                        //     if let Event::Transfer(t) = ev {
                        //         println!("Transfer signal received: {:?}", t);
                        //     }
                        // }
                    }
                });
                task::spawn(async move {
                    rooms.join_room(&room, i as i32, tx).await.unwrap()
                })
            })
            .collect();

        for task in join_tasks {
            task.await.unwrap();
        }

        // 并发更换主持人
        let transfer_tasks: Vec<_> = (1..CONCURRENT_USERS as i32)
            .map(|new_host| {
                let share_link = share_link.clone();
                let rooms = rooms.clone();
                task::spawn(async move {
                    rooms.change_host(&share_link, new_host).await.unwrap();
                })
            })
            .collect();

        for task in transfer_tasks {
            task.await.unwrap();
        }

        // 验证最终主持人存在且有效
        let final_host = room.host_id();
        println!("Final host: {}", final_host);
        assert!(final_host >= 1 && final_host <= CONCURRENT_USERS as i32);
        assert!(room.users().contains(&final_host));
    }

    // 测试房间自动释放压力
    #[tokio::test]
    pub async fn test_room_auto_release_stress() {
        let rooms = Rooms::new();

        let room = rooms.create_host_by(1, "AutoReleaseRoom".to_string()).await;
        let link = room.share_link();

        // 并发触发释放
        let release_tasks: Vec<_> = (0..CONCURRENT_USERS)
            .map(|_| {
                let link = link.clone();
                let rooms = rooms.clone();
                task::spawn(async move {
                    rooms.start_release_task(link.clone()).await.unwrap();
                })
            })
            .collect();

        for task in release_tasks {
            task.await.unwrap();
        }

        // 验证房间最终状态
        tokio::time::sleep(ROOM_RELEASE_DURATION + Duration::from_secs(1)).await;
        assert!(rooms.get_room_by_link(&link).is_err());
    }
}

#[cfg(test)]
mod media_lifecycle_tests {
    use super::*;
    use crate::model::chat::Payload as ChatPayload;
    use crate::service::media::{
        RoomCover, StreamSession, StreamSource, TransportMode, TransportPreference,
    };
    use bytes::Bytes;

    #[tokio::test]
    async fn test_unicast_send_to_user_only_reaches_target() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(200));
        let room = rooms.create_host_by(1, "R".into()).await;
        let (tx1, mut rx1) = mpsc::channel(16);
        let (tx2, mut rx2) = mpsc::channel(16);
        rooms.join_room(&room.share_link(), 1, tx1).await.unwrap();
        rooms.join_room(&room.share_link(), 2, tx2).await.unwrap();
        while rx1.try_recv().is_ok() {}
        while rx2.try_recv().is_ok() {}
        room.send_to_user(
            2,
            ChatSignal::event(1, -1, ChatEvent::rtc_force_stop("s1".into(), "test".into())),
        )
        .await
        .unwrap();
        assert!(rx1.try_recv().is_err());
        assert!(rx2.try_recv().is_ok());

        // Sending to a user not in room returns UserNotInRoom
        let missing = room
            .send_to_user(
                999,
                ChatSignal::event(1, -1, ChatEvent::rtc_force_stop("s1".into(), "test".into())),
            )
            .await;
        assert!(matches!(missing, Err(RoomError::UserNotInRoom)));
    }

    #[tokio::test]
    async fn test_obs_host_disconnect_with_viewers_holds_host_until_obs_ends() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(150));
        let room = rooms.create_host_by(1, "ObsRoom".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(32);
        let (tx2, mut rx2) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        room.streams()
            .insert(sid.clone(), StreamSession::new_obs(sid.clone(), 1, Some("/session/1".into())));

        // Host closes browser tab while viewer 2 is watching
        let removed = rooms.leave_room(&link, 1).await.unwrap();
        assert!(removed.is_none());
        assert_eq!(room.host_id(), 1);
        assert!(room.has_active_streams());

        // OBS stream later ends while host 1 is still offline -> deferred transfer to viewer 2
        room.streams().remove(&sid);
        let ver_before = room.obs_token_version();
        rooms.post_stream_ended_check(&link).await.unwrap();
        assert_eq!(room.host_id(), 2);
        assert!(room.obs_token_version() > ver_before);
        let _ = rx2.try_recv();
    }

    #[tokio::test]
    async fn test_empty_room_not_released_while_obs_stream_active_then_released_after_stop() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(120));
        let room = rooms.create_host_by(1, "SoloObs".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        room.streams()
            .insert(sid.clone(), StreamSession::new_obs(sid.clone(), 1, None));

        rooms.leave_room(&link, 1).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rooms.get_room_by_link(&link).is_ok());

        room.streams().remove(&sid);
        rooms.post_stream_ended_check(&link).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rooms.get_room_by_link(&link).is_err());
    }

    #[tokio::test]
    async fn test_browser_host_disconnect_tears_down_stream_and_transfers_host() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(200));
        let room = rooms.create_host_by(1, "BrowserRoom".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(32);
        let (tx2, mut rx2) = mpsc::channel(32);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        while rx2.try_recv().is_ok() {}

        let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Browser);
        room.streams().insert(
            sid.clone(),
            StreamSession::new_browser(
                sid.clone(),
                1,
                TransportPreference::Auto { p2p_max_viewers: 3 },
                TransportMode::P2p,
            ),
        );

        let removed = rooms.leave_room(&link, 1).await.unwrap();
        assert!(removed.is_some());
        assert!(!room.has_active_streams());
        assert_eq!(room.host_id(), 2);

        // Verify viewer 2 received Leave, StreamEnded("host_left"), and Transfer(2)
        let mut saw_stream_ended = false;
        let mut saw_transfer = false;
        while let Ok(sig) = rx2.try_recv() {
            match sig.payload() {
                ChatPayload::Event(ChatEvent::StreamEnded(ev)) => {
                    assert_eq!(ev.stream_id, sid);
                    assert_eq!(ev.reason, "host_left");
                    saw_stream_ended = true;
                }
                ChatPayload::Event(ChatEvent::Transfer(ev)) => {
                    assert_eq!(ev.host_id, 2);
                    saw_transfer = true;
                }
                _ => {}
            }
        }
        assert!(saw_stream_ended);
        assert!(saw_transfer);
    }

    #[tokio::test]
    async fn test_cancel_release_task_on_empty_room_with_obs_stream() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(120));
        let room = rooms.create_host_by(1, "HeadlessObs".into()).await;
        let link = room.share_link();

        // OBS stream starts directly before any WS user joins
        let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        room.streams()
            .insert(sid.clone(), StreamSession::new_obs(sid.clone(), 1, Some("/s/1".into())));
        rooms.cancel_release_task(&link);

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rooms.get_room_by_link(&link).is_ok());

        // Once OBS stops while room is still empty, post_stream_ended_check schedules release
        room.streams().remove(&sid);
        rooms.post_stream_ended_check(&link).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rooms.get_room_by_link(&link).is_err());
    }

    #[tokio::test]
    async fn test_change_host_bumps_obs_version_and_removes_old_host_stream() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(200));
        let room = rooms.create_host_by(1, "TransferRoom".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        let (tx2, _rx2) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        room.streams()
            .insert(sid.clone(), StreamSession::new_obs(sid.clone(), 1, Some("/session/obs".into())));

        let v0 = room.obs_token_version();
        assert_eq!(v0, 1);

        let old_stream = rooms.change_host(&link, 2).await.unwrap();
        assert!(old_stream.is_some());
        assert_eq!(old_stream.unwrap().stream_id, sid);
        assert!(!room.has_active_streams());
        assert_eq!(room.host_id(), 2);
        assert_eq!(room.obs_token_version(), 2);
    }

    #[tokio::test]
    async fn test_room_cover_and_stream_summaries() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(200));
        let room = rooms.create_host_by(1, "CoverRoom".into()).await;
        assert!(room.cover().is_none());

        let c1 = RoomCover::new(Bytes::from_static(b"png-bytes"), "image/png");
        let c2 = RoomCover::new(Bytes::from_static(b"png-bytes"), "image/png");
        assert_ne!(c1.etag, c2.etag);

        room.set_cover(c1.clone());
        let got = room.cover().unwrap();
        assert_eq!(got.bytes, Bytes::from_static(b"png-bytes"));
        assert_eq!(got.content_type, "image/png");
        assert_eq!(got.etag, c1.etag);

        room.clear_cover();
        assert!(room.cover().is_none());

        let sid = StreamSession::stream_id_for(&room.share_link(), 1, StreamSource::Browser);
        room.streams().insert(
            sid.clone(),
            StreamSession::new_browser(sid.clone(), 1, TransportPreference::ForceSfu, TransportMode::Sfu),
        );
        let summaries = room.stream_summaries();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].stream_id, sid);
        assert_eq!(summaries[0].publisher_id, 1);
        assert_eq!(summaries[0].source, StreamSource::Browser);
        assert_eq!(summaries[0].transport_mode, TransportMode::Sfu);
    }

    #[tokio::test]
    async fn test_viewer_leaves_making_room_empty_while_obs_active_keeps_room_alive() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(120));
        let room = rooms.create_host_by(1, "ObsViewerLeave".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        let (tx2, _rx2) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        room.streams()
            .insert(sid.clone(), StreamSession::new_obs(sid.clone(), 1, Some("/s/obs".into())));

        // Host leaves, then last viewer leaves -> 0 WS users, OBS still active
        rooms.leave_room(&link, 1).await.unwrap();
        rooms.leave_room(&link, 2).await.unwrap();
        assert_eq!(room.user_len(), 0);
        assert_eq!(room.host_id(), 1);

        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rooms.get_room_by_link(&link).is_ok());

        // OBS ends while room is empty -> now released after delay
        room.streams().remove(&sid);
        rooms.post_stream_ended_check(&link).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(rooms.get_room_by_link(&link).is_err());
    }

    #[tokio::test]
    async fn test_change_host_error_cases_and_post_stream_check_missing_room() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(200));
        let room = rooms.create_host_by(1, "ErrRoom".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();

        assert!(matches!(
            rooms.change_host(&link, 1).await,
            Err(RoomError::UserAlreadyHosting)
        ));
        assert!(matches!(
            rooms.change_host(&link, 99).await,
            Err(RoomError::UserNotInRoom)
        ));
        assert!(matches!(
            rooms.change_host("missing", 2).await,
            Err(RoomError::RoomNotFound)
        ));
        assert!(matches!(
            rooms.post_stream_ended_check("missing").await,
            Err(RoomError::RoomNotFound)
        ));
    }

    #[tokio::test]
    async fn test_leave_room_and_change_host_with_dropped_peer_receiver() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(120));

        // 1. Browser host leaves while peer 3's receiver is already dropped
        let room1 = rooms.create_host_by(1, "DropPeerLeave".into()).await;
        let link1 = room1.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        let (tx2, mut rx2) = mpsc::channel(16);
        let (tx3, rx3) = mpsc::channel(16);
        rooms.join_room(&link1, 1, tx1).await.unwrap();
        rooms.join_room(&link1, 2, tx2).await.unwrap();
        rooms.join_room(&link1, 3, tx3).await.unwrap();
        while rx2.try_recv().is_ok() {}
        drop(rx3);

        let sid1 = StreamSession::stream_id_for(&link1, 1, StreamSource::Browser);
        room1.streams().insert(
            sid1.clone(),
            StreamSession::new_browser(
                sid1.clone(),
                1,
                TransportPreference::Auto { p2p_max_viewers: 3 },
                TransportMode::P2p,
            ),
        );

        let removed = rooms.leave_room(&link1, 1).await.unwrap();
        assert_eq!(removed.as_ref().map(|s| s.stream_id.as_str()), Some(sid1.as_str()));
        assert!(!room1.has_active_streams());
        assert_ne!(room1.host_id(), 1);
        assert!(room1.users().contains(&room1.host_id()));

        let mut saw_ended = false;
        let mut saw_transfer = false;
        while let Ok(sig) = rx2.try_recv() {
            match sig.payload() {
                ChatPayload::Event(ChatEvent::StreamEnded(ev)) if ev.stream_id == sid1 => {
                    saw_ended = true;
                }
                ChatPayload::Event(ChatEvent::Transfer(_)) => {
                    saw_transfer = true;
                }
                _ => {}
            }
        }
        assert!(saw_ended);
        assert!(saw_transfer);

        // 2. Host transfer while peer 3's receiver is already dropped
        let room2 = rooms.create_host_by(10, "DropPeerTransfer".into()).await;
        let link2 = room2.share_link();
        let (t10, _r10) = mpsc::channel(16);
        let (t20, mut r20) = mpsc::channel(16);
        let (t30, r30) = mpsc::channel(16);
        rooms.join_room(&link2, 10, t10).await.unwrap();
        rooms.join_room(&link2, 20, t20).await.unwrap();
        rooms.join_room(&link2, 30, t30).await.unwrap();
        while r20.try_recv().is_ok() {}
        drop(r30);

        let sid2 = StreamSession::stream_id_for(&link2, 10, StreamSource::Obs);
        room2.streams().insert(
            sid2.clone(),
            StreamSession::new_obs(sid2.clone(), 10, Some("/s/2".into())),
        );

        let transferred_stream = rooms.change_host(&link2, 20).await.unwrap();
        assert_eq!(
            transferred_stream.as_ref().map(|s| s.stream_id.as_str()),
            Some(sid2.as_str())
        );
        assert_eq!(room2.host_id(), 20);
        assert_eq!(room2.obs_token_version(), 2);
        assert!(!room2.has_active_streams());

        let mut saw_transfer_20 = false;
        while let Ok(sig) = r20.try_recv() {
            if let ChatPayload::Event(ChatEvent::Transfer(ev)) = sig.payload() {
                if ev.host_id == 20 {
                    saw_transfer_20 = true;
                }
            }
        }
        assert!(saw_transfer_20);
    }

    #[tokio::test]
    async fn test_release_task_cleanup_when_kept_allows_subsequent_release() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(120));
        let room = rooms.create_host_by(1, "KeepThenRelease".into()).await;
        let link = room.share_link();

        // Simulate OBS stream starting without cancelling initial timer so timer wakes up while active
        let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        room.streams()
            .insert(sid.clone(), StreamSession::new_obs(sid.clone(), 1, Some("/s/obs".into())));

        tokio::time::sleep(Duration::from_millis(180)).await;
        assert!(rooms.get_room_by_link(&link).is_ok());
        // Timer must have atomically removed its own handle under the `rooms` lock
        assert!(!rooms.release_tasks.contains_key(&link));

        // Now stream ends -> post_stream_ended_check must schedule a fresh release task and release room
        room.streams().remove(&sid);
        rooms.post_stream_ended_check(&link).await.unwrap();
        assert!(rooms.release_tasks.contains_key(&link));

        tokio::time::sleep(Duration::from_millis(180)).await;
        assert!(rooms.get_room_by_link(&link).is_err());
        assert!(!rooms.release_tasks.contains_key(&link));
    }

    #[tokio::test]
    async fn test_change_host_if_host_rejects_stale_expected_host_without_mutating() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(200));
        let room = rooms.create_host_by(1, "AtomicTransfer".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        let (tx2, _rx2) = mpsc::channel(16);
        let (tx3, _rx3) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();
        rooms.join_room(&link, 3, tx3).await.unwrap();

        let sid = StreamSession::stream_id_for(&link, 1, StreamSource::Obs);
        room.streams()
            .insert(sid.clone(), StreamSession::new_obs(sid.clone(), 1, Some("/s/obs".into())));

        // Transfer host from 1 -> 2 first
        let removed_first = rooms.change_host_if_host(&link, 1, 2).await.unwrap();
        assert_eq!(removed_first.as_ref().map(|s| s.stream_id.as_str()), Some(sid.as_str()));
        assert_eq!(room.host_id(), 2);
        let ver_after_first = room.obs_token_version();

        // Stale caller (still thinking host is 1) attempts concurrent transfer to 3 -> NotHost
        let new_sid = StreamSession::stream_id_for(&link, 2, StreamSource::Browser);
        room.streams().insert(
            new_sid.clone(),
            StreamSession::new_browser(new_sid.clone(), 2, TransportPreference::P2pOnly, TransportMode::P2p),
        );
        let stale_err = rooms.change_host_if_host(&link, 1, 3).await.unwrap_err();
        assert!(matches!(stale_err, RoomError::NotHost));
        assert_eq!(room.host_id(), 2);
        assert_eq!(room.obs_token_version(), ver_after_first);
        assert!(room.streams().contains_key(&new_sid));

        // Actual host 2 succeeds
        let removed_second = rooms.change_host_if_host(&link, 2, 3).await.unwrap();
        assert_eq!(removed_second.as_ref().map(|s| s.stream_id.as_str()), Some(new_sid.as_str()));
        assert_eq!(room.host_id(), 3);
    }

    #[tokio::test]
    async fn test_set_and_clear_cover_if_host_rejects_former_host_after_transfer() {
        let rooms = Rooms::with_release_duration(Duration::from_millis(200));
        let room = rooms.create_host_by(1, "CoverGuard".into()).await;
        let link = room.share_link();
        let (tx1, _rx1) = mpsc::channel(16);
        let (tx2, _rx2) = mpsc::channel(16);
        rooms.join_room(&link, 1, tx1).await.unwrap();
        rooms.join_room(&link, 2, tx2).await.unwrap();

        let host2_cover = RoomCover::new(bytes::Bytes::from_static(b"host2-cover"), "image/png");
        let host1_stale = RoomCover::new(bytes::Bytes::from_static(b"host1-stale"), "image/png");

        rooms.change_host_if_host(&link, 1, 2).await.unwrap();
        rooms.set_cover_if_host(&link, 2, host2_cover.clone()).unwrap();

        // Former host finishing a slow upload must get NotHost without overwriting host 2's cover.
        let err = rooms.set_cover_if_host(&link, 1, host1_stale).unwrap_err();
        assert!(matches!(err, RoomError::NotHost));
        assert_eq!(room.cover().unwrap().etag, host2_cover.etag);

        // Former host cannot clear host 2's cover either.
        let clear_err = rooms.clear_cover_if_host(&link, 1).unwrap_err();
        assert!(matches!(clear_err, RoomError::NotHost));
        assert!(room.cover().is_some());

        // Current host 2 can clear cleanly.
        rooms.clear_cover_if_host(&link, 2).unwrap();
        assert!(room.cover().is_none());
    }
}
