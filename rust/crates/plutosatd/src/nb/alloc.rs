//! Allocation of the user channels (nbiq 0..3 and 5..7; 0..3 on a 2.0
//! core; never the overview, 4) to their owners: the users' narrowband
//! sessions and background tasks (the FT8 / FT4 decoder, the recorder's
//! channels, the beacon lock) that take one of the same channels. Every
//! owner holds at most one channel; the lowest free channel is given out;
//! a request when all are taken fails with [`NoFreeChannel`]. Channels are
//! named by their nbiq channel number.

use serde::Serialize;

/// Who holds a channel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Owner {
    /// A user's narrowband session.
    Session { id: u32 },
    /// A background task ("ft8": the FT8 / FT4 decoder).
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
    /// (nbiq channel, owner), lowest channel first.
    slots: Vec<(usize, Option<Owner>)>,
}

impl Allocator {
    /// The nbiq channels `chans` to give out.
    pub fn new(chans: impl IntoIterator<Item = usize>) -> Allocator {
        let mut a = Allocator { slots: Vec::new() };
        a.set_channels(chans);
        a
    }

    /// Give out the nbiq channels `chans` from now on (the core's): owners
    /// of channels that remain keep them; the owners of the others lose
    /// theirs (returned).
    pub fn set_channels(&mut self, chans: impl IntoIterator<Item = usize>) -> Vec<Owner> {
        let mut chans: Vec<usize> = chans.into_iter().collect();
        chans.sort_unstable();
        chans.dedup();
        let mut old = std::mem::take(&mut self.slots);
        self.slots = chans
            .into_iter()
            .map(|c| (c, old.iter_mut().find(|(o, _)| *o == c).and_then(|(_, w)| w.take())))
            .collect();
        old.into_iter().filter_map(|(_, w)| w).collect()
    }

    /// The nbiq channels given out.
    pub fn list(&self) -> Vec<usize> {
        self.slots.iter().map(|(c, _)| *c).collect()
    }

    /// How many channels there are.
    pub fn channels(&self) -> usize {
        self.slots.len()
    }

    /// A channel for `owner` (the one it holds already, if any).
    pub fn allocate(&mut self, owner: Owner) -> Result<usize, NoFreeChannel> {
        if let Some(c) = self.channel_of(&owner) {
            return Ok(c);
        }
        let n = self.slots.len();
        let s = self.slots.iter_mut().find(|(_, w)| w.is_none()).ok_or(NoFreeChannel { channels: n })?;
        s.1 = Some(owner);
        Ok(s.0)
    }

    /// Give back the channel of `owner` (returns it).
    pub fn release(&mut self, owner: &Owner) -> Option<usize> {
        let s = self.slots.iter_mut().find(|(_, w)| w.as_ref() == Some(owner))?;
        s.1 = None;
        Some(s.0)
    }

    pub fn channel_of(&self, owner: &Owner) -> Option<usize> {
        self.slots.iter().find(|(_, w)| w.as_ref() == Some(owner)).map(|(c, _)| *c)
    }

    /// The owner of nbiq channel `c`.
    pub fn owner(&self, c: usize) -> Option<&Owner> {
        self.slots.iter().find(|(o, _)| *o == c).and_then(|(_, w)| w.as_ref())
    }

    pub fn free(&self) -> usize {
        self.slots.iter().filter(|(_, w)| w.is_none()).count()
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
        let mut a = Allocator::new(0..4);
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
        let mut a = Allocator::new(0..4);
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

    #[test]
    fn eight_channel_core_skips_the_overview() {
        let mut a = Allocator::new(crate::nb::hw::user_channels(8));
        assert_eq!(a.channels(), 7);
        let got: Vec<usize> = (0..7).map(|i| a.allocate(s(i)).unwrap()).collect();
        assert_eq!(got, vec![0, 1, 2, 3, 5, 6, 7]);
        assert_eq!(a.allocate(s(9)), Err(NoFreeChannel { channels: 7 }));
        assert_eq!(a.owner(4), None);
        assert_eq!(a.owner(5), Some(&s(4)));
        assert_eq!(a.release(&s(5)), Some(6));
        assert_eq!(a.allocate(s(9)), Ok(6));
        // a 2.0 core: channels 5..7 go, their owners lose them
        let lost = a.set_channels(crate::nb::hw::user_channels(5));
        assert_eq!(lost, vec![s(4), s(9), s(6)]);
        assert_eq!((a.list(), a.free()), (vec![0, 1, 2, 3], 0));
        assert_eq!(a.channel_of(&s(3)), Some(3));
    }
}
