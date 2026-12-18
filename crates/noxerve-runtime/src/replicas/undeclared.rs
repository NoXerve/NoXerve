//! Listings for objects that this worker does not declare.
//!
//! A worker that catches up waits for an answer about each object it
//! declares from every worker it hears of. Workers that run other versions
//! of the package may declare other objects: one that does not declare an
//! object serves no request for it, and still answers for it, with the pins
//! that an earlier start, which declared the object, left in its data
//! directory. It stays silent if it cannot read them: an answer that leaves
//! a pin out would be wrong.

use super::*;
use crate::hold::desk::Stored;
use crate::wire::{HoldFrame, HoldMessage};

impl Replicas {
    /// Answers the listing `id` of `link`'s worker, which started in `lost`
    /// after it lost its state, for an object this worker does not declare.
    pub(crate) fn list_undeclared(
        mesh: &Arc<Mesh>,
        link: &Arc<Link>,
        object: Object,
        id: u64,
        lost: Option<Incarnation>,
    ) {
        mesh.step_pins(pins::Input::Asked(link.worker));
        let (mesh, link) = (mesh.clone(), link.clone());
        mesh.driver.clone().spawn(async move {
            let this = &mesh.state;
            let of = lost.map(|incarnation| Recovered {
                worker: link.worker,
                incarnation,
            });
            if !this.record_losses(&mesh, of.as_slice()).await {
                return;
            }
            let (dir, of) = (this.dir.get().cloned(), object.clone());
            let read = move || match (dir, of) {
                (None, _) => Ok(Vec::new()),
                (Some(dir), Object::Register(name)) => stored_registers(&dir, &name),
                (Some(dir), Object::Hold(name)) => {
                    Ok(stored_hold(&dir, &name)?.into_iter().collect())
                }
            };
            let pins = match mesh.driver.block(read).await {
                Ok(Ok(pins)) => pins,
                Ok(Err(e)) => {
                    return mesh.fault(format!("cannot read the pins of {object:?}: {e}"));
                }
                Err(_) => return,
            };
            let Listing {
                universe,
                view,
                complete,
                lost,
                losses,
            } = this.listing(&mesh, link.worker);
            let _ = link.post(&match object {
                Object::Register(name) => Frame::State(StateFrame {
                    name,
                    message: StateMessage::RegisterKeysAnswer {
                        id,
                        pins,
                        universe,
                        view,
                        complete,
                        lost,
                        losses,
                    },
                }),
                Object::Hold(name) => {
                    let pin = pins.into_iter().next();
                    Frame::Hold(HoldFrame {
                        name,
                        key: None,
                        message: HoldMessage::PinAnswer {
                            id,
                            pinned: pin.is_some(),
                            voters: pin.as_ref().map_or_else(Vec::new, |p| p.set.clone()),
                            grew_from: pin.map_or_else(Vec::new, |p| p.from),
                            universe,
                            view,
                            complete,
                            lost,
                            losses,
                        },
                    })
                }
            });
        });
    }
}

/// The pins of the register `name` in `dir`, the directory of the register
/// replicas.
fn stored_registers(dir: &StoragePath, name: &str) -> std::io::Result<Vec<wire::KeyPin>> {
    let dir = dir.join(hex(name.as_bytes()));
    let mut pins = Vec::new();
    for file in dir.list()? {
        let Some(key) = unhex(&file) else {
            continue;
        };
        let Some(bytes) = dir.join(&file).read()? else {
            continue;
        };
        let d: DurableRegister = stored(&bytes)?;
        if !d.set.is_empty() {
            pins.push(wire::KeyPin {
                key,
                set: d.set,
                from: d.from,
                sealed: d.sealed.map_or_else(Vec::new, |s| s.to),
            });
        }
    }
    Ok(pins)
}

/// The voter set of the hold `name` that its voter was pinned to, beside
/// `dir`, the directory of the register replicas.
fn stored_hold(dir: &StoragePath, name: &str) -> std::io::Result<Option<wire::KeyPin>> {
    let Some(bytes) = crate::hold::voter_file(&dir.parent(), name)?.read()? else {
        return Ok(None);
    };
    let d: Stored = stored(&bytes)?;
    let Some(set) = d.voters.filter(|_| !d.lost) else {
        return Ok(None);
    };
    let moves = d.moving.map_or_else(Vec::new, |m| m.moves);
    let last = moves.into_iter().next_back().filter(|m| m.to == set);
    Ok(Some(wire::KeyPin {
        key: Vec::new(),
        from: last.map_or_else(Vec::new, |m| m.from),
        set,
        sealed: Vec::new(),
    }))
}

fn stored<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> std::io::Result<T> {
    wire::from_cbor(bytes)
        .map_err(|f| std::io::Error::new(std::io::ErrorKind::InvalidData, f.message))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::disallowed_methods)]

    use super::*;

    /// A start that no longer declares an object finds the pins that the
    /// start before it stored, and fails on one it cannot read.
    #[tokio::test]
    async fn the_pins_of_an_object_no_longer_declared_are_found() {
        let temp = tempfile::tempdir().unwrap();
        let data = StoragePath::files(temp.path());
        let declared = BTreeMap::from([("r".to_string(), StateKind::Register)]);
        let before = Replicas::new(1, 1, declared);
        before.open_dir(&data, false).unwrap();
        let driver = Driver::os(Arc::new(noxerve_net::PeerKey::generate().unwrap()));
        let query = Request::Query {
            id: RequestId::default(),
            epoch: 0,
        };
        let k = ("r".to_string(), b"key".to_vec());
        let set = [1, 2, 3];
        before.decide(&driver, &k, 2, &set, query).await.unwrap();
        crate::hold::store_voter(&data, "h", 1, &[1, 4, 5], 2);

        let registers = data.join("registers");
        let pins = stored_registers(&registers, "r").unwrap();
        let of = |p: &wire::KeyPin| (p.key.clone(), p.set.clone(), p.from.clone());
        assert_eq!(
            pins.iter().map(of).collect::<Vec<_>>(),
            [(b"key".to_vec(), vec![1, 2, 3], vec![])]
        );
        let voters = stored_hold(&registers, "h").unwrap().map(|p| p.set);
        assert_eq!(voters, Some(vec![1, 4, 5]));
        assert_eq!(stored_registers(&registers, "none").unwrap(), []);
        assert_eq!(stored_hold(&registers, "none").unwrap(), None);

        let file = registers.join(hex(b"r")).join(hex(b"key"));
        file.write(b"not a record").unwrap();
        assert!(stored_registers(&registers, "r").is_err());
    }
}
