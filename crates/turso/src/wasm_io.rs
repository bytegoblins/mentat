//! Turso's in-memory IO with a JavaScript clock, for the browser
//! (`wasm32-unknown-unknown`). `MemoryIO` reads `std::time`, which panics on
//! that target; everything else is delegated unchanged.

use std::sync::Arc;

use turso_core::io::FileId;
use turso_core::{Clock, File, MemoryIO, MonotonicInstant, OpenFlags, WallClockInstant, IO};

pub struct JsClockMemoryIO(MemoryIO);

impl JsClockMemoryIO {
    pub fn new() -> Self {
        JsClockMemoryIO(MemoryIO::new())
    }
}

impl Default for JsClockMemoryIO {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for JsClockMemoryIO {
    fn current_time_monotonic(&self) -> MonotonicInstant {
        // Date.now() exists in every JS host (performance.now() doesn't), in ms.
        MonotonicInstant::from_nanos((js_sys::Date::now() * 1e6) as u128)
    }

    fn current_time_wall_clock(&self) -> WallClockInstant {
        let ms = js_sys::Date::now();
        WallClockInstant {
            secs: (ms / 1000.0).floor() as i64,
            micros: (ms.rem_euclid(1000.0) * 1000.0) as u32,
        }
    }
}

impl IO for JsClockMemoryIO {
    fn open_file(
        &self,
        path: &str,
        flags: OpenFlags,
        direct: bool,
    ) -> turso_core::Result<Arc<dyn File>> {
        self.0.open_file(path, flags, direct)
    }

    fn remove_file(&self, path: &str) -> turso_core::Result<()> {
        self.0.remove_file(path)
    }

    fn file_id(&self, path: &str) -> turso_core::Result<FileId> {
        self.0.file_id(path)
    }

    fn supports_shared_wal_coordination(&self) -> bool {
        self.0.supports_shared_wal_coordination()
    }

    fn is_memory(&self) -> bool {
        self.0.is_memory()
    }

    fn step(&self) -> turso_core::Result<()> {
        self.0.step()
    }
}
