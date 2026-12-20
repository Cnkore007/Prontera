//! The client's walkability grid of one map (`*_dynamicmapdata.bytes`).
//!
//! Ported from upstream `Maps/NavGrid.cs`. The format is little-endian and uncompressed: a
//! 12 x i32 header (width at byte 20, height at 24, block size at 28), a block table of
//! 16-byte entries (normal cell data at byte 0, extra layers at byte 8 and their count at
//! byte 12), 4 bytes per cell (byte 0 bit 7 walkable, i16 height in cm at byte 2) and 8-byte
//! extra layers {flags, i16 height, u16 x, u16 z}. Cells are 1 m, so world x,z is the cell
//! index; a few maps carry extra height layers over the same cell.
//!
//! `NavGrid.Reachable` floods the walkable layers from one or more seed points and is used by
//! arrival/random-spot selection and content audits.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::io;
use std::path::Path;

/// The client accepts a walkable layer within this height of the queried y
/// (`SceneSpaceDynamic._isStaticWalkable`).
pub const WALK_HEIGHT_TOLERANCE: f32 = 2.0;

const HEADER_SIZE: usize = 48;
const BLOCK_ENTRY_SIZE: usize = 16;
const OTHER_LAYER_SIZE: usize = 8;
/// `CanWalk` samples the segment every half metre (`NavGrid.CanWalk`).
const SAMPLE_METRES: f32 = 0.5;
const DIAGONAL: f32 = std::f32::consts::SQRT_2;
/// Largest width/height the format can address (extra layer coordinates are u16).
const MAX_SIZE: i32 = u16::MAX as i32;

/// Largest defensive search radius accepted from callers.
const MAX_NEAREST_CELLS: i32 = 64;

/// The walkability grid of one map, immutable after loading.
#[derive(Debug)]
pub struct NavGrid {
    data: Vec<u8>,
    width: i32,
    height: i32,
    block_size: i32,
    blocks_x: i32,
}

impl NavGrid {
    /// Reads and validates one grid file.
    pub fn load(path: &Path) -> io::Result<Self> {
        Self::from_bytes(&crate::read_regular_file(path, crate::MAX_NAV_FILE_BYTES)?)
    }

    /// Parses a grid, refusing truncated files instead of indexing out of bounds later.
    pub fn from_bytes(data: &[u8]) -> io::Result<Self> {
        if data.len() < HEADER_SIZE {
            return Err(bad("nav grid is shorter than its header"));
        }
        let width = i32_at(data, 20);
        let height = i32_at(data, 24);
        let block_size = i32_at(data, 28);
        if width <= 0
            || height <= 0
            || block_size <= 0
            || width > MAX_SIZE
            || height > MAX_SIZE
            || block_size > MAX_SIZE
        {
            return Err(bad("nav grid has an unusable size"));
        }
        let blocks_x =
            ((i64::from(width) + i64::from(block_size) - 1) / i64::from(block_size)) as i32;
        let blocks_y =
            ((i64::from(height) + i64::from(block_size) - 1) / i64::from(block_size)) as i32;
        let blocks = i64::from(blocks_x) * i64::from(blocks_y);
        let cells = i64::from(block_size) * i64::from(block_size) * 4;
        let table_end = HEADER_SIZE as i64 + blocks * BLOCK_ENTRY_SIZE as i64;
        if table_end > data.len() as i64 {
            return Err(bad("nav grid block table is truncated"));
        }
        for block in 0..blocks {
            let entry = HEADER_SIZE + block as usize * BLOCK_ENTRY_SIZE;
            let normal = i32_at(data, entry);
            if normal < 0 || i64::from(normal) + cells > data.len() as i64 {
                return Err(bad("nav grid cell data is truncated"));
            }
            let other_pos = i32_at(data, entry + 8);
            let other_count = i32_at(data, entry + 12);
            if other_count > 0
                && (other_pos < 0
                    || i64::from(other_pos) + i64::from(other_count) * OTHER_LAYER_SIZE as i64
                        > data.len() as i64)
            {
                return Err(bad("nav grid extra layers are truncated"));
            }
        }
        Ok(Self {
            data: data.to_vec(),
            width,
            height,
            block_size,
            blocks_x,
        })
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    fn inside(&self, x: i32, z: i32) -> bool {
        x >= 0 && z >= 0 && x < self.width && z < self.height
    }

    /// Height layers of cell floor(x), floor(z): `(walkable, height in m)`. The cell's own
    /// layer comes first, then the extra layers recorded for the same cell.
    pub fn layers(&self, x: f32, z: f32) -> Layers<'_> {
        let cx = x.floor() as i32;
        let cz = z.floor() as i32;
        let mut layers = Layers {
            data: &self.data,
            cx,
            cz,
            cell: 0,
            other_pos: 0,
            other_count: 0,
            next: DONE,
        };
        if !self.inside(cx, cz) {
            return layers;
        }
        let block = (cz / self.block_size * self.blocks_x + cx / self.block_size) as usize;
        let entry = HEADER_SIZE + block * BLOCK_ENTRY_SIZE;
        let normal = i32_at(&self.data, entry);
        layers.other_pos = i32_at(&self.data, entry + 8).max(0) as usize;
        layers.other_count = i32_at(&self.data, entry + 12).max(0) as usize;
        layers.cell = normal as usize
            + ((cz % self.block_size * self.block_size + cx % self.block_size) * 4) as usize;
        layers.next = -1;
        layers
    }

    /// Whether any walkable layer of the cell under (x, z) is within the height tolerance of y.
    pub fn is_walkable(&self, x: f32, y: f32, z: f32) -> bool {
        self.layers(x, z)
            .any(|(walkable, height)| walkable && (height - y).abs() <= WALK_HEIGHT_TOLERANCE)
    }

    /// Height of the walkable layer nearest to `y_hint`, or `None` when the cell is not walkable.
    pub fn walk_height(&self, x: f32, z: f32, y_hint: f32) -> Option<f32> {
        let mut best: Option<f32> = None;
        for (walkable, height) in self.layers(x, z) {
            if walkable && best.is_none_or(|value| (height - y_hint).abs() < (value - y_hint).abs())
            {
                best = Some(height);
            }
        }
        best
    }

    /// The walkable layer under (x, z) nearest to y within the height tolerance.
    fn layer(&self, x: f32, y: f32, z: f32) -> Option<(i32, i32, usize, f32)> {
        let cx = x.floor() as i32;
        let cz = z.floor() as i32;
        let mut best = None;
        let mut best_distance = f32::MAX;
        for (index, (walkable, height)) in self.layers(x, z).enumerate() {
            if !walkable {
                continue;
            }
            let distance = (height - y).abs();
            if distance <= WALK_HEIGHT_TOLERANCE && distance < best_distance {
                best = Some((cx, cz, index, height));
                best_distance = distance;
            }
        }
        best
    }

    /// Walkable layers reachable on foot from the seed points. The fill follows the same
    /// height tolerance as `can_walk`; a seed on no walkable layer contributes nothing.
    pub fn reachable(&self, seeds: &[[f32; 3]]) -> NavReach {
        let mut reached = HashSet::new();
        let mut open = VecDeque::new();
        for &[x, y, z] in seeds {
            if let Some((cx, cz, index, height)) = self.layer(x, y, z) {
                if reached.insert((cx, cz, index)) {
                    open.push_back((cx, cz, height));
                }
            }
        }
        while let Some((cx, cz, height)) = open.pop_front() {
            for dx in -1..=1 {
                for dz in -1..=1 {
                    if dx == 0 && dz == 0 {
                        continue;
                    }
                    let Some((nx, nz, index, next_height)) =
                        self.layer((cx + dx) as f32 + 0.5, height, (cz + dz) as f32 + 0.5)
                    else {
                        continue;
                    };
                    if reached.insert((nx, nz, index)) {
                        open.push_back((nx, nz, next_height));
                    }
                }
            }
        }
        NavReach { layers: reached }
    }

    /// The point itself on its walkable layer nearest to `y_hint`, else the centre of the
    /// nearest walkable cell at most `cells` cells away (any height), else `None`.
    ///
    /// A client standing at the edge of a wall can report a position in a cell the 1 m grid
    /// marks blocked, and its y need not match the layer (inferred).
    pub fn nearest_walkable(&self, x: f32, z: f32, y_hint: f32, cells: i32) -> Option<[f32; 3]> {
        if !x.is_finite() || !z.is_finite() || !y_hint.is_finite() {
            return None;
        }
        if let Some(own) = self.walk_height(x, z, y_hint) {
            return Some([x, own, z]);
        }
        let cx = x.floor() as i32;
        let cz = z.floor() as i32;
        let cells = cells.clamp(0, MAX_NEAREST_CELLS);
        let mut best: Option<[f32; 3]> = None;
        let mut best_distance = f32::MAX;
        for dx in -cells..=cells {
            for dz in -cells..=cells {
                let (Some(px_cell), Some(pz_cell)) = (cx.checked_add(dx), cz.checked_add(dz))
                else {
                    continue;
                };
                let px = px_cell as f32 + 0.5;
                let pz = pz_cell as f32 + 0.5;
                let distance = (px - x) * (px - x) + (pz - z) * (pz - z);
                if distance < best_distance {
                    if let Some(height) = self.walk_height(px, pz, y_hint) {
                        best = Some([px, height, pz]);
                        best_distance = distance;
                    }
                }
            }
        }
        best
    }

    /// The point itself on its walkable layer, else the nearest walkable cell centre within
    /// the same height tolerance. Unlike [`Self::nearest_walkable`], this never jumps to a
    /// different floor (`SceneService.StandStillNavProblem`).
    pub fn walkable_near(&self, x: f32, y: f32, z: f32) -> Option<[f32; 3]> {
        self.layer(x, y, z)
            .map(|(_, _, _, height)| [x, height, z])
            .or_else(|| {
                let cx = x.floor() as i32;
                let cz = z.floor() as i32;
                let mut best: Option<[f32; 3]> = None;
                let mut best_distance = f32::MAX;
                for dx in -1..=1 {
                    for dz in -1..=1 {
                        let (Some(nx), Some(nz)) = (cx.checked_add(dx), cz.checked_add(dz)) else {
                            continue;
                        };
                        let Some((_, _, _, height)) =
                            self.layer(nx as f32 + 0.5, y, nz as f32 + 0.5)
                        else {
                            continue;
                        };
                        let px = nx as f32 + 0.5;
                        let pz = nz as f32 + 0.5;
                        let distance = (px - x) * (px - x) + (pz - z) * (pz - z);
                        if distance < best_distance {
                            best = Some([px, height, pz]);
                            best_distance = distance;
                        }
                    }
                }
                best
            })
    }

    /// Length of a route `find_path` returns, from its start point along its legs.
    pub fn route_length(ax: f32, az: f32, route: &[[f32; 3]]) -> f32 {
        let mut length = 0.0;
        let mut x = ax;
        let mut z = az;
        for point in route {
            length += ((point[0] - x) * (point[0] - x) + (point[2] - z) * (point[2] - z)).sqrt();
            x = point[0];
            z = point[2];
        }
        length
    }

    /// Whether the straight 2D segment from a to b crosses only walkable cells, sampled every
    /// half metre with heights followed cell by cell (the client's direct-walk check).
    pub fn can_walk(&self, ax: f32, ay: f32, az: f32, bx: f32, bz: f32) -> bool {
        self.can_walk_with_end_y(ax, ay, az, bx, bz).is_some()
    }

    /// [`Self::can_walk`] plus the actual destination-layer height. Following the layers is
    /// important on ramps and between floors: the final point must use the reached height,
    /// not the height at the start of the segment.
    pub fn can_walk_with_end_y(&self, ax: f32, ay: f32, az: f32, bx: f32, bz: f32) -> Option<f32> {
        let dx = bx - ax;
        let dz = bz - az;
        let steps = (((dx * dx + dz * dz).sqrt() / SAMPLE_METRES).ceil() as i32).max(1);
        let mut y = ay;
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let x = ax + dx * t;
            let z = az + dz * t;
            let height = self.walk_height(x, z, y)?;
            if (height - y).abs() > WALK_HEIGHT_TOLERANCE {
                return None;
            }
            y = height;
        }
        Some(y)
    }

    /// A walkable route from a to b: A* over the 1 m cells (8 neighbours, no corner cutting,
    /// heights followed as [`Self::can_walk`] does), pulled into straight legs of at most
    /// `max_leg` m that `can_walk` accepts from the end of the leg before (the first from a
    /// itself). The points to walk to in order, the last one b; `None` when b is not reached
    /// within `max_nodes` expanded cells.
    #[allow(clippy::too_many_arguments)] // the upstream signature: three floats per point
    pub fn find_path(
        &self,
        ax: f32,
        ay: f32,
        az: f32,
        bx: f32,
        bz: f32,
        max_leg: f32,
        max_nodes: usize,
    ) -> Option<Vec<[f32; 3]>> {
        let sx = ax.floor() as i32;
        let sz = az.floor() as i32;
        let gx = bx.floor() as i32;
        let gz = bz.floor() as i32;
        if !self.inside(sx, sz) || !self.inside(gx, gz) {
            return None;
        }
        if within(ax, az, bx, bz, max_leg) {
            if let Some(y) = self.can_walk_with_end_y(ax, ay, az, bx, bz) {
                return Some(vec![[bx, y, bz]]);
            }
        }
        let start = sz * self.width + sx;
        let goal = gz * self.width + gx;
        let mut parent: HashMap<i32, i32> = HashMap::new();
        let mut cost: HashMap<i32, f32> = HashMap::new();
        let mut height: HashMap<i32, f32> = HashMap::new();
        let mut closed: HashSet<i32> = HashSet::new();
        let mut open = BinaryHeap::new();
        parent.insert(start, -1);
        cost.insert(start, 0.0);
        height.insert(start, ay);
        open.push(OpenNode {
            priority: heuristic(sx, sz, gx, gz),
            cell: start,
        });
        while let Some(OpenNode { cell, .. }) = open.pop() {
            if !closed.insert(cell) {
                continue;
            }
            if cell == goal {
                let end_y = height[&cell];
                return Some(self.pull(
                    ax,
                    ay,
                    az,
                    [bx, end_y, bz],
                    cell,
                    &parent,
                    &height,
                    max_leg,
                ));
            }
            if closed.len() > max_nodes {
                return None;
            }
            let cx = cell % self.width;
            let cz = cell / self.width;
            let g = cost[&cell];
            let y = height[&cell];
            for dx in -1..=1 {
                for dz in -1..=1 {
                    if dx == 0 && dz == 0 {
                        continue;
                    }
                    let diagonal = dx != 0 && dz != 0;
                    if diagonal
                        && (self.step(cx + dx, cz, y).is_none()
                            || self.step(cx, cz + dz, y).is_none())
                    {
                        continue;
                    }
                    let Some(ny) = self.step(cx + dx, cz + dz, y) else {
                        continue;
                    };
                    let next = (cz + dz) * self.width + cx + dx;
                    let ng = g + if diagonal { DIAGONAL } else { 1.0 };
                    if closed.contains(&next) || cost.get(&next).is_some_and(|old| *old <= ng) {
                        continue;
                    }
                    cost.insert(next, ng);
                    parent.insert(next, cell);
                    height.insert(next, ny);
                    open.push(OpenNode {
                        priority: ng + heuristic(cx + dx, cz + dz, gx, gz),
                        cell: next,
                    });
                }
            }
        }
        None
    }

    /// The walkable layer of the cell under (x, z) nearest to y within the tolerance.
    fn step(&self, x: i32, z: i32, y: f32) -> Option<f32> {
        if !self.inside(x, z) {
            return None;
        }
        let found = self.walk_height(x as f32 + 0.5, z as f32 + 0.5, y)?;
        ((found - y).abs() <= WALK_HEIGHT_TOLERANCE).then_some(found)
    }

    /// The cell chain back to the start as cell centres, then each leg stretched to the
    /// farthest cell in a straight walk (`NavGrid.Pull`). A start whose straight line to the
    /// next cell grazes a wall goes through its own cell's centre first.
    #[allow(clippy::too_many_arguments)] // the search tables travel together
    fn pull(
        &self,
        ax: f32,
        ay: f32,
        az: f32,
        end: [f32; 3],
        goal: i32,
        parent: &HashMap<i32, i32>,
        height: &HashMap<i32, f32>,
        max_leg: f32,
    ) -> Vec<[f32; 3]> {
        let mut cells = vec![end];
        let mut cell = parent.get(&goal).copied().unwrap_or(-1);
        while cell >= 0 {
            let Some(&up) = parent.get(&cell) else {
                break;
            };
            if up < 0 {
                break;
            }
            cells.push([
                (cell % self.width) as f32 + 0.5,
                height.get(&cell).copied().unwrap_or(0.0),
                (cell / self.width) as f32 + 0.5,
            ]);
            cell = up;
        }
        cells.reverse();
        let mut legs = Vec::new();
        let mut from = [ax, ay, az];
        if !self.can_walk(ax, ay, az, cells[0][0], cells[0][2]) {
            from = [ax.floor() + 0.5, ay, az.floor() + 0.5];
            legs.push(from);
        }
        let mut index = 0;
        while index < cells.len() {
            let mut last = index;
            while last + 1 < cells.len()
                && within(
                    from[0],
                    from[2],
                    cells[last + 1][0],
                    cells[last + 1][2],
                    max_leg,
                )
                && self.can_walk(
                    from[0],
                    from[1],
                    from[2],
                    cells[last + 1][0],
                    cells[last + 1][2],
                )
            {
                last += 1;
            }
            legs.push(cells[last]);
            from = cells[last];
            index = last + 1;
        }
        legs
    }
}

const DONE: i32 = -2;

/// The height layers of one cell, as [`NavGrid::layers`] yields them.
pub struct Layers<'a> {
    data: &'a [u8],
    cx: i32,
    cz: i32,
    cell: usize,
    other_pos: usize,
    other_count: usize,
    /// `-1` the cell's own layer is next, then extra layer indexes, `DONE` past the end.
    next: i32,
}

impl Iterator for Layers<'_> {
    type Item = (bool, f32);

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == -1 {
            self.next = 0;
            return Some(read_layer(self.data, self.cell));
        }
        while self.next >= 0 && (self.next as usize) < self.other_count {
            let at = self.other_pos + self.next as usize * OTHER_LAYER_SIZE;
            self.next += 1;
            if u16_at(self.data, at + 4) == self.cx as u16
                && u16_at(self.data, at + 6) == self.cz as u16
            {
                return Some(read_layer(self.data, at));
            }
        }
        self.next = DONE;
        None
    }
}

/// The walkable layers reached by [`NavGrid::reachable`].
#[derive(Debug, Default)]
pub struct NavReach {
    layers: HashSet<(i32, i32, usize)>,
}

impl NavReach {
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// Whether the walkable layer under (x, y, z) belongs to the reached set.
    pub fn contains(&self, nav: &NavGrid, x: f32, y: f32, z: f32) -> bool {
        nav.layer(x, y, z)
            .is_some_and(|(cx, cz, index, _)| self.layers.contains(&(cx, cz, index)))
    }
}

/// A cell or extra layer: byte 0 bit 7 is walkable, i16 at byte 2 is height in cm.
fn read_layer(data: &[u8], at: usize) -> (bool, f32) {
    (data[at] & 0x80 != 0, f32::from(i16_at(data, at + 2)) * 0.01)
}

fn within(ax: f32, az: f32, bx: f32, bz: f32, distance: f32) -> bool {
    (bx - ax) * (bx - ax) + (bz - az) * (bz - az) <= distance * distance
}

/// Octile distance to the goal, admissible for the 8-neighbour grid.
fn heuristic(x: i32, z: i32, gx: i32, gz: i32) -> f32 {
    let dx = (x - gx).abs();
    let dz = (z - gz).abs();
    (dx.max(dz)) as f32 + (std::f32::consts::SQRT_2 - 1.0) * (dx.min(dz)) as f32
}

/// One open cell; `BinaryHeap` is a max-heap, so the ordering is reversed to pop the
/// lowest f-score first.
#[derive(Debug, Clone, Copy, PartialEq)]
struct OpenNode {
    priority: f32,
    cell: i32,
}

impl Eq for OpenNode {}

impl Ord for OpenNode {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .priority
            .total_cmp(&self.priority)
            .then_with(|| self.cell.cmp(&other.cell))
    }
}

impl PartialOrd for OpenNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn bad(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn i32_at(data: &[u8], offset: usize) -> i32 {
    i32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ])
}

fn i16_at(data: &[u8], offset: usize) -> i16 {
    i16::from_le_bytes([data[offset], data[offset + 1]])
}

fn u16_at(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

/// Builds a synthetic grid file for tests: every listed cell blocked, every cell at
/// `default_height_cm` unless `heights` overrides it, plus extra layers.
/// Builds a deterministic nav-grid fixture for synthetic-map tests.
pub fn synthetic_grid(
    width: i32,
    height: i32,
    blocked: &[(i32, i32)],
    heights: &[((i32, i32), i16)],
    default_height_cm: i16,
    extras: &[(i32, i32, bool, i16)],
) -> Vec<u8> {
    const BLOCK: i32 = 30;
    let blocks_x = (width + BLOCK - 1) / BLOCK;
    let blocks_y = (height + BLOCK - 1) / BLOCK;
    let blocks = (blocks_x * blocks_y) as usize;
    let table_end = HEADER_SIZE + blocks * BLOCK_ENTRY_SIZE;
    let cells_end = table_end + blocks * (BLOCK * BLOCK) as usize * 4;
    let mut data = vec![0u8; cells_end + extras.len() * OTHER_LAYER_SIZE];
    data[20..24].copy_from_slice(&width.to_le_bytes());
    data[24..28].copy_from_slice(&height.to_le_bytes());
    data[28..32].copy_from_slice(&BLOCK.to_le_bytes());
    for cz in 0..blocks_y {
        for cx in 0..blocks_x {
            let block = (cz * blocks_x + cx) as usize;
            let entry = HEADER_SIZE + block * BLOCK_ENTRY_SIZE;
            let normal = table_end + block * (BLOCK * BLOCK) as usize * 4;
            data[entry..entry + 4].copy_from_slice(&(normal as i32).to_le_bytes());
            for row in 0..BLOCK {
                for column in 0..BLOCK {
                    let x = cx * BLOCK + column;
                    let z = cz * BLOCK + row;
                    let at = normal + ((row * BLOCK + column) * 4) as usize;
                    let walkable = x < width && z < height && !blocked.contains(&(x, z));
                    let height = heights
                        .iter()
                        .find(|((hx, hz), _)| *hx == x && *hz == z)
                        .map_or(default_height_cm, |(_, height)| *height);
                    data[at] = if walkable { 0x80 } else { 0 };
                    data[at + 2..at + 4].copy_from_slice(&height.to_le_bytes());
                }
            }
        }
    }
    let mut per_block: Vec<Vec<(i32, i32, bool, i16)>> = vec![Vec::new(); blocks];
    for extra in extras {
        let (bx, bz) = (extra.0 / BLOCK, extra.1 / BLOCK);
        if extra.0 >= 0 && extra.1 >= 0 && bx < blocks_x && bz < blocks_y {
            per_block[(bz * blocks_x + bx) as usize].push(*extra);
        }
    }
    let mut other_pos = cells_end;
    for (block, list) in per_block.iter().enumerate() {
        let entry = HEADER_SIZE + block * BLOCK_ENTRY_SIZE;
        data[entry + 8..entry + 12].copy_from_slice(&(other_pos as i32).to_le_bytes());
        data[entry + 12..entry + 16].copy_from_slice(&(list.len() as i32).to_le_bytes());
        for extra in list {
            data[other_pos] = if extra.2 { 0x80 } else { 0 };
            data[other_pos + 2..other_pos + 4].copy_from_slice(&extra.3.to_le_bytes());
            data[other_pos + 4..other_pos + 6].copy_from_slice(&(extra.0 as u16).to_le_bytes());
            data[other_pos + 6..other_pos + 8].copy_from_slice(&(extra.1 as u16).to_le_bytes());
            other_pos += OTHER_LAYER_SIZE;
        }
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_cells_heights_and_extra_layers() {
        let data = synthetic_grid(4, 4, &[(1, 1)], &[((3, 0), -75)], 0, &[(2, 2, true, 300)]);
        let grid = NavGrid::from_bytes(&data).expect("a valid grid");
        assert_eq!((grid.width(), grid.height()), (4, 4));
        assert_eq!(grid.layers(0.5, 0.5).collect::<Vec<_>>(), vec![(true, 0.0)]);
        assert!(grid.is_walkable(0.5, 0.0, 0.5));
        assert!(!grid.is_walkable(1.5, 0.0, 1.5));
        assert_eq!(grid.walk_height(3.5, 0.5, 0.0), Some(-0.75));
        // The extra layer shares the cell and the height hint picks between them.
        let mut layers: Vec<_> = grid.layers(2.5, 2.5).collect();
        layers.sort_by(|a, b| a.1.total_cmp(&b.1));
        assert_eq!(layers, vec![(true, 0.0), (true, 3.0)]);
        assert_eq!(grid.walk_height(2.5, 2.5, 2.9), Some(3.0));
        assert_eq!(grid.walk_height(2.5, 2.5, 0.1), Some(0.0));
    }

    #[test]
    fn nearest_walkable_uses_the_nearest_cell_centre() {
        let blocked: Vec<(i32, i32)> = (0..5)
            .flat_map(|z| (0..5).map(move |x| (x, z)))
            .filter(|cell| *cell != (2, 2))
            .collect();
        let grid = NavGrid::from_bytes(&synthetic_grid(5, 5, &blocked, &[], 0, &[])).unwrap();
        assert_eq!(
            grid.nearest_walkable(1.6, 2.6, 0.0, 1),
            Some([2.5, 0.0, 2.5])
        );
        assert_eq!(grid.nearest_walkable(1.6, 2.6, 0.0, 0), None);
        assert_eq!(grid.nearest_walkable(f32::MAX, 0.0, 0.0, i32::MAX), None);
        assert_eq!(grid.nearest_walkable(0.0, 0.0, f32::NAN, 1), None);
        assert_eq!(grid.walkable_near(f32::MAX, 0.0, 0.0), None);
    }

    #[test]
    fn can_walk_follows_the_height_tolerance() {
        let step: Vec<((i32, i32), i16)> = (0..4).map(|z| ((2, z), 150)).collect();
        let grid = NavGrid::from_bytes(&synthetic_grid(4, 4, &[], &step, 0, &[])).unwrap();
        // A 1.5 m rise is within the 2 m tolerance; a 5 m wall is not.
        assert!(grid.can_walk(0.5, 0.0, 0.5, 3.5, 0.5));
        let wall: Vec<((i32, i32), i16)> = (0..4).map(|z| ((2, z), 500)).collect();
        let grid = NavGrid::from_bytes(&synthetic_grid(4, 4, &[], &wall, 0, &[])).unwrap();
        assert!(!grid.can_walk(0.5, 0.0, 0.5, 3.5, 0.5));
    }

    #[test]
    fn walk_end_height_and_astar_goal_use_the_reached_layer() {
        let step: Vec<((i32, i32), i16)> = (2..4)
            .flat_map(|x| (0..4).map(move |z| ((x, z), 150)))
            .collect();
        let grid = NavGrid::from_bytes(&synthetic_grid(4, 4, &[], &step, 0, &[])).unwrap();
        assert_eq!(grid.can_walk_with_end_y(0.5, 0.0, 0.5, 3.5, 0.5), Some(1.5));
        let direct = grid
            .find_path(0.5, 0.0, 0.5, 3.5, 0.5, f32::MAX, 100)
            .unwrap();
        assert_eq!(direct.last().copied(), Some([3.5, 1.5, 0.5]));

        let wall: Vec<(i32, i32)> = (0..5).map(|z| (3, z)).collect();
        let mut ramp: Vec<((i32, i32), i16)> = (3..=5)
            .flat_map(|x| (4..=5).map(move |z| ((x, z), 150)))
            .collect();
        ramp.push(((4, 2), 150));
        let grid = NavGrid::from_bytes(&synthetic_grid(6, 6, &wall, &ramp, 0, &[])).unwrap();
        assert!(!grid.can_walk(1.5, 0.0, 2.5, 4.5, 2.5));
        let route = grid
            .find_path(1.5, 0.0, 2.5, 4.5, 2.5, f32::MAX, 60000)
            .expect("A* reaches the raised destination around the wall");
        assert_eq!(route.last().copied(), Some([4.5, 1.5, 2.5]));
    }

    #[test]
    fn find_path_walks_around_a_wall_and_gives_up_on_a_sealed_cell() {
        let wall: Vec<(i32, i32)> = (0..5).map(|z| (3, z)).collect();
        let grid = NavGrid::from_bytes(&synthetic_grid(6, 6, &wall, &[], 0, &[])).unwrap();
        assert!(!grid.can_walk(1.5, 0.0, 2.5, 4.5, 2.5));
        let route = grid
            .find_path(1.5, 0.0, 2.5, 4.5, 2.5, f32::MAX, 60000)
            .expect("a way round the wall");
        assert_eq!(route.last().copied(), Some([4.5, 0.0, 2.5]));
        assert!(route.iter().any(|point| point[2] >= 5.0));
        assert!(NavGrid::route_length(1.5, 2.5, &route) > 4.0);

        let seal = [
            (2, 2),
            (3, 2),
            (4, 2),
            (2, 3),
            (4, 3),
            (2, 4),
            (3, 4),
            (4, 4),
        ];
        let grid = NavGrid::from_bytes(&synthetic_grid(6, 6, &seal, &[], 0, &[])).unwrap();
        assert!(grid
            .find_path(0.5, 0.0, 0.5, 3.5, 3.5, f32::MAX, 60000)
            .is_none());
    }

    #[test]
    fn reachable_floods_around_walls_but_not_through_them() {
        let wall: Vec<(i32, i32)> = (0..6).map(|z| (3, z)).collect();
        let grid = NavGrid::from_bytes(&synthetic_grid(6, 6, &wall, &[], 0, &[])).unwrap();
        let reach = grid.reachable(&[[1.5, 0.0, 2.5]]);
        assert!(!reach.is_empty());
        assert!(reach.contains(&grid, 2.5, 0.0, 2.5));
        assert!(!reach.contains(&grid, 4.5, 0.0, 2.5));
        assert!(grid.reachable(&[[3.5, 0.0, 2.5]]).is_empty());
    }

    #[test]
    fn reachable_respects_height_layers() {
        let wall: Vec<((i32, i32), i16)> = (0..4).map(|z| ((2, z), 500)).collect();
        let grid = NavGrid::from_bytes(&synthetic_grid(4, 4, &[], &wall, 0, &[])).unwrap();
        let reach = grid.reachable(&[[0.5, 0.0, 0.5]]);
        assert!(reach.contains(&grid, 1.5, 0.0, 1.5));
        assert!(!reach.contains(&grid, 3.5, 0.0, 1.5));

        let grid =
            NavGrid::from_bytes(&synthetic_grid(3, 3, &[], &[], 0, &[(1, 1, true, 300)])).unwrap();
        let upper = grid.reachable(&[[1.5, 3.0, 1.5]]);
        assert!(upper.contains(&grid, 1.5, 3.0, 1.5));
        assert!(!upper.contains(&grid, 1.5, 0.0, 1.5));
    }

    #[test]
    fn refuses_truncated_files() {
        assert!(NavGrid::from_bytes(&[0; 16]).is_err());
        let mut data = synthetic_grid(4, 4, &[], &[], 0, &[]);
        data.truncate(60);
        assert!(NavGrid::from_bytes(&data).is_err());
    }
}
