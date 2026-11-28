//! The DXR 1.1 port, piece 1: the triangles of one of the title's own
//! bottom-level structures, as a host acceleration structure takes them.
//!
//! The title builds its structures in the console GPU's node format
//! ([`crate::bvh`]) and walks them in its own programs, one node test at a
//! time (`docs/fork-ray-tracing.md`). DXR 1.1 (`RayQuery`) walks a
//! structure the host's driver builds from triangles, so the port needs
//! the triangles behind each of the title's structures. The title never
//! describes them to the host; they are in the structure itself: every
//! triangle a ray can hit sits in a triangle node, with its three vertices.
//!
//! [`flatten`] walks a structure from its root as a ray could, every box
//! the node test can enter, and lists each triangle it reaches once, its
//! vertices in the order [`bvh::triangle_vertices`] gives (so the host's
//! barycentrics are the title's I and J, and its front face, clockwise, is
//! the title's), with the node pointer that named it. A host hit's
//! primitive index is then a place in that list, and the pointer is what
//! the title's own walk would have reached.
//!
//! This is the reference: the card's version of the walk (a compute pass
//! after the title's builder and its unpacking of the static structures)
//! must give the same list, and its tests compare against this one, as the
//! node test's do against [`crate::bvh`].
//!
//! The title's dynamic structures are not always whole (some overlap each
//! other; `docs/fork-ray-tracing.md`, known gaps), so the walk is bounded:
//! nodes outside the structure, nodes met twice and kinds a bottom level
//! does not have are counted and left out, and it stops at a number of
//! nodes.

use crate::bvh;
use std::collections::HashSet;

/// One triangle of a structure.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Triangle {
    /// The vertex neither barycentric weighs, then I's, then J's.
    pub vertices: [[f32; 3]; 3],
    /// The title's node pointer that names it: the triangle node's offset
    /// in 8-byte units from the structure's base, and the triangle (0-3)
    /// in the low bits.
    pub pointer: u64,
}

/// What was left out of a walk, by cause.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Left {
    /// Pointers to a node outside the structure.
    pub outside: usize,
    /// Box nodes reached a second time (a structure written over can loop).
    pub again: usize,
    /// Instance or procedural nodes (kinds 6 and 7) in a bottom level.
    pub other: usize,
    /// Nodes that could not be read.
    pub unread: usize,
    /// The walk stopped at its limit with this many pointers not followed.
    pub stopped: usize,
}

impl Left {
    /// Nothing was left out.
    pub fn none(&self) -> bool {
        *self == Self::default()
    }
}

/// A structure's triangles.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Flattened {
    pub triangles: Vec<Triangle>,
    pub left: Left,
}

/// Where a structure lies, for [`flatten`].
#[derive(Debug, Clone, Copy)]
pub struct Structure {
    /// The byte address node pointers count from.
    pub base: u64,
    /// The bytes from `base` that belong to it (its size in 64-byte nodes
    /// times 64, header dword 1).
    pub size: u64,
    /// The root's node pointer (header dword 12).
    pub root: u64,
}

/// The triangles a ray can reach in `structure`. `read` gives the first 28
/// dwords at a byte address (a 64-byte node's dwords 16-27 are not read);
/// at most `limit` nodes are read.
pub fn flatten(structure: Structure, read: &mut dyn FnMut(u64) -> Option<[u32; 28]>, limit: usize) -> Flattened {
    let mut out = Flattened::default();
    let mut boxes_seen: HashSet<u64> = HashSet::new();
    let mut triangles_seen: HashSet<u64> = HashSet::new();
    let mut stack = vec![structure.root];
    let mut read_nodes = 0usize;
    while let Some(pointer) = stack.pop() {
        let offset = (pointer >> 3) << 6;
        let kind = bvh::kind(pointer);
        let bytes = if kind == 5 { 128 } else { 64 };
        if offset.checked_add(bytes).is_none_or(|end| end > structure.size) {
            out.left.outside += 1;
            continue;
        }
        let address = structure.base.wrapping_add(offset);
        match kind {
            0..=3 => {
                if !triangles_seen.insert(pointer) {
                    // Two boxes that name one triangle: the host must hold
                    // it once, or a ray would hit it twice.
                    continue;
                }
            }
            4 | 5 => {
                if !boxes_seen.insert(address) {
                    out.left.again += 1;
                    continue;
                }
            }
            _ => {
                out.left.other += 1;
                continue;
            }
        }
        if read_nodes == limit {
            out.left.stopped = stack.len() + 1;
            break;
        }
        read_nodes += 1;
        let Some(words) = read(address) else {
            out.left.unread += 1;
            continue;
        };
        match kind {
            0..=3 => out.triangles.push(Triangle {
                vertices: bvh::triangle_vertices(&words, kind),
                pointer,
            }),
            _ => {
                let bounds = if kind == 4 { bvh::boxes16(&words) } else { bvh::boxes32(&words) };
                // Last child pushed first, so the list keeps child order.
                for (child, b) in bvh::children(&words).iter().zip(&bounds).rev() {
                    // What the node test never returns: no child, or a box
                    // switched off (minimum x NaN).
                    if *child != bvh::NONE && !b[0].is_nan() {
                        stack.push(u64::from(*child));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bvh::tests::{box32, box16, triangles};
    use crate::bvh::{Ray, NONE};
    use std::collections::HashMap;

    const BASE: u64 = 0x40_0000_0000;

    /// A structure in memory: nodes by their offset from `BASE`.
    struct Memory(HashMap<u64, [u32; 28]>);

    impl Memory {
        fn reader(&self) -> impl FnMut(u64) -> Option<[u32; 28]> + '_ {
            |address| self.0.get(&(address - BASE)).copied()
        }
    }

    /// The pointer of the node at `offset` (a multiple of 64) of `kind`.
    fn at(offset: u64, kind: u32) -> u32 {
        (offset >> 6 << 3) as u32 | kind
    }

    /// The bounds of some points, a little wider.
    fn around(points: &[[f32; 3]]) -> [f32; 6] {
        let mut b = [f32::INFINITY, f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
        for p in points {
            for a in 0..3 {
                b[a] = b[a].min(p[a] - 0.01);
                b[3 + a] = b[3 + a].max(p[a] + 0.01);
            }
        }
        b
    }

    const OFF: [f32; 6] = [f32::NAN; 6];

    /// A small structure as the title's builder lays one out: a 32-bit root
    /// box with a 16-bit box and a triangle node under it, the 16-bit box
    /// over two triangle nodes, one with a pair of triangles.
    fn world() -> (Memory, Structure) {
        let near = [[0.0, 2.0, 5.0], [2.0, -2.0, 5.0], [-2.0, -2.0, 5.0]];
        let pair = [[4.0, 0.0, 8.0], [6.0, 0.0, 8.0], [4.0, 2.0, 8.0], [6.0, 2.0, 8.0]];
        let far = [[-6.0, 0.0, 12.0], [-4.0, 0.0, 12.0], [-5.0, 2.0, 12.0]];
        let mut m = HashMap::new();
        // Offsets: root 0x40 (128 bytes), box16 0xc0, triangle nodes 0x100,
        // 0x140, 0x180.
        m.insert(0x100, triangles(&near, 1 | 2 << 2));
        // Triangle 0 (0, 1, 2) and 1 (1, 3, 2) of the node.
        m.insert(0x140, triangles(&pair, (1 | 2 << 2) | (1 | 2 << 2) << 8));
        m.insert(0x180, triangles(&far, 1 | 2 << 2));
        m.insert(
            0xc0,
            box16(
                [at(0x140, 0), at(0x140, 1), at(0x180, 0), NONE],
                [around(&pair[..3]), around(&pair[1..]), around(&far), OFF],
            ),
        );
        let all: Vec<[f32; 3]> = pair.iter().chain(&far).copied().collect();
        m.insert(
            0x40,
            box32([at(0xc0, 4), at(0x100, 0), NONE, NONE], [around(&all), around(&near), OFF, OFF]),
        );
        (Memory(m), Structure { base: BASE, size: 0x1c0, root: u64::from(at(0x40, 5)) })
    }

    /// The nearest hit along `ray` as the title's programs find it: a walk
    /// with a stack, the node test at each node.
    fn walked(memory: &Memory, s: Structure, ray: &Ray) -> Option<(f32, u64)> {
        let mut stack = vec![s.root];
        let mut best: Option<(f32, u64)> = None;
        while let Some(p) = stack.pop() {
            let words = memory.0[&((p >> 3) << 6)];
            let r = bvh::intersect(&words, bvh::kind(p), ray, true);
            if bvh::kind(p) >= 4 {
                stack.extend(r.iter().rev().filter(|&&c| c != NONE).map(|&c| u64::from(c)));
            } else {
                let [t, det, ..] = r.map(f32::from_bits);
                if t != f32::INFINITY && det != 0.0 {
                    let t = t / det;
                    if best.is_none_or(|(b, _)| t < b) {
                        best = Some((t, p));
                    }
                }
            }
        }
        best
    }

    /// The nearest hit among a flat list, as a host structure gives it.
    fn listed(list: &[Triangle], ray: &Ray) -> Option<(f32, u64)> {
        let mut best: Option<(f32, u64)> = None;
        for t in list {
            let [n, det, ..] = bvh::triangle(&t.vertices, ray);
            if n != f32::INFINITY && det != 0.0 {
                let d = n / det;
                if best.is_none_or(|(b, _)| d < b) {
                    best = Some((d, t.pointer));
                }
            }
        }
        best
    }

    #[test]
    fn every_reachable_triangle_is_listed_once_in_child_order() {
        let (memory, s) = world();
        let got = flatten(s, &mut memory.reader(), 100);
        assert!(got.left.none(), "{:?}", got.left);
        let pointers: Vec<u64> = got.triangles.iter().map(|t| t.pointer).collect();
        assert_eq!(pointers, [at(0x140, 0), at(0x140, 1), at(0x180, 0), at(0x100, 0)].map(u64::from));
        // The vertices are those the node test uses, in its order.
        for t in &got.triangles {
            let words = memory.0[&((t.pointer >> 3) << 6)];
            assert_eq!(t.vertices, bvh::triangle_vertices(&words, bvh::kind(t.pointer)));
        }
    }

    #[test]
    fn the_list_gives_the_hits_the_titles_walk_gives() {
        let (memory, s) = world();
        let list = flatten(s, &mut memory.reader(), 100).triangles;
        let mut hits = 0;
        for xi in -14..=14 {
            for yi in -6..=6 {
                for d in [[0.0, 0.0, 1.0], [0.05, -0.02, 1.0], [-0.1, 0.07, 1.0]] {
                    let ray = Ray::new([xi as f32 * 0.5, yi as f32 * 0.5, 0.0], d, 1000.0);
                    let (a, b) = (walked(&memory, s, &ray), listed(&list, &ray));
                    assert_eq!(a, b, "ray {ray:?}");
                    hits += usize::from(a.is_some());
                }
            }
        }
        assert!(hits > 40, "the rays should hit something: {hits}");
    }

    #[test]
    fn a_box_switched_off_or_missing_hides_what_is_under_it() {
        let (mut memory, s) = world();
        // The root's second box switched off: the near triangle is out of
        // reach of every ray, so it is not listed.
        let mut root = memory.0[&0x40];
        root[4 + 6] = f32::NAN.to_bits();
        memory.0.insert(0x40, root);
        let got = flatten(s, &mut memory.reader(), 100);
        assert!(got.triangles.iter().all(|t| t.pointer != u64::from(at(0x100, 0))));
        assert_eq!(got.triangles.len(), 3);
    }

    #[test]
    fn a_structure_written_over_is_walked_with_bounds() {
        let (mut memory, s) = world();
        // The 16-bit box names the root (a loop), a node past the end and
        // an instance.
        let mut b = memory.0[&0xc0];
        b[1] = at(0x40, 5);
        b[2] = at(0x4000, 0);
        b[3] = at(0x180, 6);
        // Every child gets the first one's bounds, so none is switched off.
        let mut bounds = bvh::boxes16(&b);
        for n in 1..4 {
            bounds[n] = bounds[0];
        }
        memory.0.insert(0xc0, box16(bvh::children(&b), bounds));
        let got = flatten(s, &mut memory.reader(), 100);
        assert_eq!(got.left, Left { outside: 1, again: 1, other: 1, unread: 0, stopped: 0 });
        // A limit stops the walk and says so.
        let short = flatten(s, &mut memory.reader(), 2);
        assert!(short.left.stopped > 0);
        assert!(short.triangles.len() < got.triangles.len());
    }

    #[test]
    fn a_triangle_named_by_two_boxes_is_listed_once() {
        let (mut memory, s) = world();
        let mut root = memory.0[&0x40];
        // The root's third child: the near triangle again.
        root[2] = at(0x100, 0);
        for k in 0..6 {
            root[4 + 12 + k] = root[4 + 6 + k];
        }
        memory.0.insert(0x40, root);
        let got = flatten(s, &mut memory.reader(), 100);
        let near = got.triangles.iter().filter(|t| t.pointer == u64::from(at(0x100, 0))).count();
        assert_eq!(near, 1);
        assert!(got.left.none());
    }
}
