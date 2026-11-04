//! Allocation of the user channels (nbiq 0..3) to their owners: the users'
//! narrowband sessions and, later, background decoders (FT8 / FT4) that
//! take one of the same channels. Every owner holds at most one channel;
//! the lowest free channel is given out; a request when all are taken fails
//! with [`NoFreeChannel`].

use serde::Serialize;

/// Who holds a channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Owner {
    /// A user's narrowband session.
    Session { id: u32 },
    /// A background task (e.g. "ft8"); none in this milestone.
    Background { name: String },
}

/// All channels are taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoFreeChannel {
    pub channels: usize,
}

impl std::fmt::Display for NoFreeChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no free narrowband channel (all {} are in use)", self.channels)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allocator {
    slots: Vec<Option<Owner>>,
}

impl Allocator {
    /// `n` user channels (0..n).
    pub fn new(n: usize) -> Allocator {
        Allocator { slots: vec![None; n] }
    }

    pub fn channels(&self) -> usize {
        self.slots.len()
    }

    /// A channel for `owner` (the one it holds already, if any).
    pub fn allocate(&mut self, owner: Owner) -> Result<usize, NoFreeChannel> {
        if let Some(c) = self.channel_of(&owner) {
            return Ok(c);
        }
        let c = self.slots.iter().position(|s| s.is_none()).ok_or(NoFreeChannel { channels: self.slots.len() })?;
        self.slots[c] = Some(owner);
        Ok(c)
    }

    /// Give back the channel of `owner` (returns it).
    pub fn release(&mut self, owner: &Owner) -> Option<usize> {
        let c = self.channel_of(owner)?;
        self.slots[c] = None;
        Some(c)
    }

    pub fn channel_of(&self, owner: &Owner) -> Option<usize> {
        self.slots.iter().position(|s| s.as_ref() == Some(owner))
    }

    pub fn owner(&self, c: usize) -> Option<&Owner> {
        self.slots.get(c).and_then(|s| s.as_ref())
    }

    pub fn free(&self) -> usize {
        self.slots.iter().filter(|s| s.is_none()).count()
    }

    pub fn in_use(&self) -> usize {
        self.slots.len() - self.free()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(id: u32) -> Owner {
        Owner::Session { id }
    }

    #[test]
    fn four_users_then_no_free_channel() {
        let mut a = Allocator::new(4);
        for i in 0..4 {
            assert_eq!(a.allocate(s(i)), Ok(i as usize));
        }
        assert_eq!(a.allocate(s(9)), Err(NoFreeChannel { channels: 4 }));
        assert_eq!(a.allocate(s(2)), Ok(2), "an owner keeps its channel");
        assert_eq!(a.release(&s(1)), Some(1));
        assert_eq!(a.release(&s(1)), None);
        assert_eq!(a.allocate(s(9)), Ok(1), "lowest free");
        assert_eq!(a.free(), 0);
        assert!(NoFreeChannel { channels: 4 }.to_string().contains("no free narrowband channel"));
    }

    #[test]
    fn background_decoder_takes_a_user_channel() {
        let mut a = Allocator::new(4);
        let ft8 = Owner::Background { name: "ft8".into() };
        assert_eq!(a.allocate(ft8.clone()), Ok(0));
        for i in 0..3 {
            assert_eq!(a.allocate(s(i)), Ok(i as usize + 1));
        }
        assert!(a.allocate(s(5)).is_err(), "three users and the decoder fill the core");
        assert_eq!(a.owner(0), Some(&ft8));
        a.release(&ft8);
        assert_eq!(a.allocate(s(5)), Ok(0));
        assert_eq!(serde_json::to_value(a.owner(0)).unwrap(), serde_json::json!({"kind": "session", "id": 5}));
    }
}
