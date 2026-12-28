//! The picture path of a chip as the kernel draws it: sensors, receivers and the nodes that give
//! frames, with the links between them. A way from a sensor to a node is found by walking the
//! links, so no chip and no board is named here.

use super::ioctl::{self, Arg};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

pub const SENSOR: u32 = 0x0002_0001;
pub const FLASH: u32 = 0x0002_0002;
pub const LENS: u32 = 0x0002_0003;
pub const VIDEO: u32 = 0x0001_0001;

const LINK_ENABLED: u32 = 1;
const LINK_IMMUTABLE: u32 = 2;
const LINK_KIND: u32 = 0xf000_0000;
const LINK_INTERFACE: u32 = 0x1000_0000;
const LINK_ANCILLARY: u32 = 0x2000_0000;
const PAD_SINK: u32 = 1;

#[derive(Debug, Clone)]
pub struct Entity {
    pub id: u32,
    pub name: String,
    pub function: u32,
    /// The device file, when the kernel offers one.
    pub node: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy)]
pub struct Pad {
    pub id: u32,
    pub entity: u32,
    pub sink: bool,
    pub index: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct Link {
    pub from: u32,
    pub to: u32,
    pub flags: u32,
}

/// One step of the way: out of `from`, into `to`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub from: (u32, u32),
    pub to: (u32, u32),
    fixed: bool,
}

#[derive(Debug, Default, Clone)]
pub struct Graph {
    pub entities: Vec<Entity>,
    pub pads: Vec<Pad>,
    pub links: Vec<Link>,
    /// Sensor and the lens or flash that belongs to it.
    pub helpers: Vec<(u32, u32)>,
}

pub struct Media {
    file: File,
    pub path: PathBuf,
    pub driver: String,
    pub graph: Graph,
}

impl Media {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = ioctl::open(path)?;
        let mut info = Arg::<256>::default();
        ioctl::call(&file, ioctl::MEDIA_INFO, &mut info)?;
        let graph = read(&file)?;
        Ok(Self { file, path: path.into(), driver: info.text(0, 16), graph })
    }

    /// Keeps other programs away while the camera works. The sound and video service of the
    /// system takes the same lock, so both see each other.
    pub fn lock(&self) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // SAFETY: a plain call on an open file.
        match unsafe { libc::lockf(self.file.as_raw_fd(), libc::F_TLOCK, 0) } {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }

    fn link(&self, s: &Step, on: bool) -> io::Result<()> {
        let mut a = Arg::<52>::default();
        a.put(0, s.from.0);
        a.put(4, s.from.1);
        a.put(8, 2);
        a.put(20, s.to.0);
        a.put(24, s.to.1);
        a.put(28, 1);
        a.put(40, on as u32);
        ioctl::call(&self.file, ioctl::MEDIA_LINK, &mut a)
    }

    /// Opens the way for a stream: every other link that can be moved is taken away first, for a
    /// receiver takes one sensor at a time.
    pub fn connect(&mut self, way: &[Step]) -> io::Result<()> {
        self.graph = read(&self.file)?;
        for s in self.graph.movable_and_enabled() {
            if !way.iter().any(|w| w.from == s.from && w.to == s.to) {
                let _ = self.link(&s, false);
            }
        }
        for s in way.iter().filter(|s| !s.fixed) {
            self.link(s, true)?;
        }
        Ok(())
    }
}

fn read(file: &File) -> io::Result<Graph> {
    // First the counts, then the lists. Something may be plugged in between: ask again then.
    for _ in 0..4 {
        let mut t = Arg::<72>::default();
        ioctl::call(file, ioctl::MEDIA_TOPOLOGY, &mut t)?;
        let sizes = [96usize, 112, 32, 40];
        let mut lists: Vec<Vec<u8>> =
            sizes.iter().enumerate().map(|(i, s)| vec![0u8; t.u32(8 + i * 16) as usize * s]).collect();
        for (i, l) in lists.iter_mut().enumerate() {
            t.put64(16 + i * 16, l.as_mut_ptr() as u64);
        }
        match ioctl::call(file, ioctl::MEDIA_TOPOLOGY, &mut t) {
            Ok(()) => return Ok(parse(&lists[0], &lists[1], &lists[2], &lists[3], &node_of)),
            Err(e) if e.raw_os_error() == Some(libc::ENOSPC) => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::ResourceBusy.into())
}

fn node_of(major: u32, minor: u32) -> Option<PathBuf> {
    let link = std::fs::read_link(format!("/sys/dev/char/{major}:{minor}")).ok()?;
    Some(Path::new("/dev").join(link.file_name()?))
}

fn parse(ent: &[u8], int: &[u8], pad: &[u8], lnk: &[u8], node: &dyn Fn(u32, u32) -> Option<PathBuf>) -> Graph {
    let u = |b: &[u8], at: usize| u32::from_ne_bytes(b[at..at + 4].try_into().unwrap());
    let mut g = Graph::default();
    let faces: HashMap<u32, (u32, u32)> = int.chunks_exact(112).map(|b| (u(b, 0), (u(b, 48), u(b, 52)))).collect();
    for b in ent.chunks_exact(96) {
        g.entities.push(Entity { id: u(b, 0), name: ioctl::text(&b[4..68]), function: u(b, 68), node: None });
    }
    for b in pad.chunks_exact(32) {
        g.pads.push(Pad { id: u(b, 0), entity: u(b, 4), sink: u(b, 8) & PAD_SINK != 0, index: u(b, 12) });
    }
    for b in lnk.chunks_exact(40) {
        let (from, to, flags) = (u(b, 4), u(b, 8), u(b, 12));
        match flags & LINK_KIND {
            0 => g.links.push(Link { from, to, flags }),
            LINK_INTERFACE => {
                if let (Some(&(ma, mi)), Some(e)) = (faces.get(&from), g.entities.iter_mut().find(|e| e.id == to)) {
                    e.node = node(ma, mi);
                }
            }
            LINK_ANCILLARY => g.helpers.push((from, to)),
            _ => {}
        }
    }
    g
}

impl Graph {
    pub fn entity(&self, id: u32) -> Option<&Entity> {
        self.entities.iter().find(|e| e.id == id)
    }

    /// Bare sensors. A USB camera calls its input a sensor too, but takes no orders for it.
    pub fn sensors(&self) -> impl Iterator<Item = &Entity> {
        self.entities.iter().filter(|e| e.function == SENSOR && e.node.is_some())
    }

    /// The lens or flash of a sensor.
    pub fn helper(&self, sensor: u32, function: u32) -> Option<&Entity> {
        self.helpers.iter().filter(|h| h.0 == sensor).filter_map(|h| self.entity(h.1)).find(|e| e.function == function)
    }

    fn step(&self, l: &Link) -> Option<Step> {
        let pad = |id| self.pads.iter().find(|p| p.id == id);
        let (a, b) = (pad(l.from)?, pad(l.to)?);
        Some(Step { from: (a.entity, a.index), to: (b.entity, b.index), fixed: l.flags & LINK_IMMUTABLE != 0 })
    }

    fn movable_and_enabled(&self) -> Vec<Step> {
        self.links
            .iter()
            .filter(|l| l.flags & (LINK_ENABLED | LINK_IMMUTABLE) == LINK_ENABLED)
            .filter_map(|l| self.step(l))
            .collect()
    }

    /// All ways from a sensor to nodes that give frames, the shortest first.
    pub fn ways(&self, sensor: u32) -> Vec<Vec<Step>> {
        let mut out = Vec::new();
        let mut queue = VecDeque::from([(sensor, Vec::<Step>::new())]);
        let mut seen = HashSet::from([sensor]);
        while let Some((at, way)) = queue.pop_front() {
            if at != sensor && self.entity(at).is_some_and(|e| e.function == VIDEO) {
                out.push(way);
                continue;
            }
            for s in self.links.iter().filter_map(|l| self.step(l)).filter(|s| s.from.0 == at) {
                if seen.insert(s.to.0) {
                    let mut w = way.clone();
                    w.push(s);
                    queue.push_back((s.to.0, w));
                }
            }
        }
        out
    }
}

/// All media devices of the machine.
pub fn all() -> Vec<Media> {
    let mut v: Vec<PathBuf> = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("media")))
        .collect();
    v.sort();
    v.iter().filter_map(|p| Media::open(p).ok()).collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Two sensors, two receivers that take either, one node each.
    pub fn board() -> Graph {
        let e = |id, name: &str, function| Entity { id, name: name.into(), function, node: None };
        let p = |id, entity, sink, index| Pad { id, entity, sink, index };
        let l = |from, to, flags| Link { from, to, flags };
        Graph {
            entities: vec![e(1, "back", SENSOR), e(2, "front", SENSOR), e(3, "rx0", 0), e(4, "rx1", 0), e(5, "v0", VIDEO), e(6, "v1", VIDEO), e(7, "motor", LENS)],
            pads: vec![
                p(10, 1, false, 0), p(20, 2, false, 0), p(30, 3, true, 0), p(31, 3, false, 1),
                p(40, 4, true, 0), p(41, 4, false, 1), p(50, 5, true, 0), p(60, 6, true, 0),
            ],
            links: vec![l(10, 30, 1), l(10, 40, 0), l(20, 30, 0), l(20, 40, 0), l(31, 50, 3), l(41, 60, 3)],
            helpers: vec![(1, 7)],
        }
    }

    #[test]
    fn a_way_leads_from_every_sensor_to_a_node() {
        let g = board();
        let w = g.ways(2);
        assert_eq!(w.len(), 2);
        assert_eq!(w[0].iter().map(|s| s.to.0).collect::<Vec<_>>(), [3, 5]);
        assert_eq!((w[0][0].from, w[0][0].to), ((2, 0), (3, 0)));
        assert!(w[0][1].fixed && !w[0][0].fixed);
    }

    #[test]
    fn the_motor_belongs_to_its_sensor() {
        let g = board();
        assert_eq!(g.helper(1, LENS).unwrap().name, "motor");
        assert!(g.helper(2, LENS).is_none() && g.helper(1, FLASH).is_none());
        assert_eq!(g.movable_and_enabled().len(), 1);
    }
}
