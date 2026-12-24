//! Who is in the room.
//!
//! The person who created the room keeps the official list, and only they can invite. That way two
//! people can never both let in "the last" participant.
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;

/// Everyone in a room, including you.
pub const MAX_PEOPLE: usize = 4;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Member {
    pub id: EndpointId,
    pub name: String,
    /// Where this PC was last reached, newest first.
    #[serde(default)]
    pub addrs: Vec<SocketAddr>,
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Room {
    /// Nobody means this PC created the room.
    owner: Option<EndpointId>,
    version: u64,
    /// Everyone except you.
    others: Vec<Member>,
}

impl Room {
    pub fn others(&self) -> &[Member] {
        &self.others
    }
    pub fn member(&self, id: &EndpointId) -> Option<&Member> {
        self.others.iter().find(|m| m.id == *id)
    }
    pub fn owner(&self) -> Option<EndpointId> {
        self.owner
    }
    pub fn is_mine(&self) -> bool {
        self.owner.is_none()
    }
    pub fn is_full(&self) -> bool {
        self.others.len() + 1 >= MAX_PEOPLE
    }

    /// Creator only. False if there is no space left.
    pub fn add(&mut self, m: Member) -> bool {
        if !self.is_mine() || self.is_full() || self.member(&m.id).is_some() {
            return false;
        }
        self.others.push(m);
        self.version += 1;
        true
    }

    /// Creator only.
    pub fn remove(&mut self, id: &EndpointId) -> bool {
        let before = self.others.len();
        if self.is_mine() {
            self.others.retain(|m| m.id != *id);
        }
        let changed = self.others.len() != before;
        self.version += changed as u64;
        changed
    }

    /// Joins someone else's room. Only possible from an empty one.
    pub fn enter(&mut self, owner: Member) -> bool {
        if !self.others.is_empty() {
            return false;
        }
        *self = Self { owner: Some(owner.id), version: 0, others: vec![owner] };
        true
    }

    /// Back to an empty room of your own.
    pub fn leave(&mut self) {
        *self = Self { version: self.version + 1, ..Self::default() };
    }

    /// The list to send to members, including the creator.
    pub fn roster(&self, me: Member) -> (u64, Vec<Member>) {
        (self.version, std::iter::once(me).chain(self.others.iter().cloned()).collect())
    }

    /// Takes over the creator's list. Lists from anyone else, old ones and oversized ones are ignored.
    pub fn apply(&mut self, from: EndpointId, version: u64, list: Vec<Member>, me: EndpointId) -> bool {
        let has = |id| list.iter().any(|m| m.id == id);
        if self.owner != Some(from) || version < self.version || list.len() > MAX_PEOPLE || !has(me) || !has(from) {
            return false;
        }
        let others = list
            .into_iter()
            .filter(|m| m.id != me)
            .map(|mut m| {
                // Addresses that worked from here beat ones that worked from the creator's PC.
                let mut addrs = self.member(&m.id).map(|o| o.addrs.clone()).unwrap_or_default();
                addrs.extend(m.addrs.iter().filter(|a| !addrs.contains(a)).cloned().collect::<Vec<_>>());
                addrs.truncate(6);
                m.addrs = addrs;
                m.name = clean_name(&m.name);
                m
            })
            .collect::<Vec<_>>();
        let changed = others != self.others;
        self.others = others;
        self.version = version;
        changed
    }

    pub fn rename(&mut self, id: &EndpointId, name: &str) -> bool {
        match self.others.iter_mut().find(|m| m.id == *id) {
            Some(m) if m.name != name => {
                m.name = name.into();
                true
            }
            _ => false,
        }
    }

    pub fn seen_at(&mut self, id: &EndpointId, addr: SocketAddr) -> bool {
        match self.others.iter_mut().find(|m| m.id == *id) {
            Some(m) if m.addrs.first() != Some(&addr) => {
                m.addrs.retain(|a| *a != addr);
                m.addrs.insert(0, addr);
                m.addrs.truncate(6);
                true
            }
            _ => false,
        }
    }
}

pub fn clean_name(s: &str) -> String {
    let s: String = s.chars().filter(|c| !c.is_control()).take(40).collect();
    if s.trim().is_empty() { "Friend".into() } else { s }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(n: u8) -> Member {
        let id = iroh::SecretKey::from_bytes(&[n; 32]).public();
        Member { id, name: format!("P{n}"), addrs: vec![] }
    }

    #[test]
    fn a_room_holds_four_people_and_no_more() {
        let mut r = Room::default();
        assert!(r.add(person(2)) && r.add(person(3)) && r.add(person(4)));
        assert!(r.is_full());
        assert!(!r.add(person(5)));
        assert_eq!(r.roster(person(1)).1.len(), 4);
        assert!(r.remove(&person(3).id));
        assert!(r.add(person(5)));
    }

    #[test]
    fn members_follow_only_the_creators_list() {
        let (me, owner) = (person(2), person(1));
        let mut r = Room::default();
        assert!(r.enter(owner.clone()));
        assert!(!r.add(person(3)), "members can't add people");
        let list = vec![owner.clone(), me.clone(), person(3)];
        assert!(!r.apply(person(3).id, 5, list.clone(), me.id), "not from the creator");
        assert!(r.apply(owner.id, 5, list.clone(), me.id));
        assert_eq!(r.others().len(), 2);
        assert!(!r.apply(owner.id, 4, vec![owner.clone(), me.clone()], me.id), "old list");
        let five = vec![owner.clone(), me.clone(), person(3), person(4), person(5)];
        assert!(!r.apply(owner.id, 6, five, me.id), "too many people");
        assert_eq!(r.others().len(), 2);
    }

    #[test]
    fn you_must_leave_before_joining_another_room() {
        let mut r = Room::default();
        r.add(person(2));
        assert!(!r.enter(person(3)));
        r.leave();
        assert!(r.enter(person(3)));
        assert!(!r.is_mine());
    }
}
