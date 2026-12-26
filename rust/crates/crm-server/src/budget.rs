//! Только дочерние процессы расчёта. Лимит адресного пространства охватывает
//! и SQLite, и аллокатор из LD_PRELOAD. На macOS отдельно считаем кучу Rust.
use std::io;

const MIB: usize = 1024 * 1024;

pub enum Work {
    Heavy,
    Search,
    Import,
    Copy,
    Migrate,
}

/// SQLITE_MMAP_MB для процесса, который только читает. Без карты каждая страница базы — отдельный системный вызов,
/// и на базе 860 МБ на них уходило 40% времени поиска. Страницы карты принадлежат кэшу файлов: при нехватке памяти
/// ядро забирает их само.
pub fn map() -> String {
    let limit = if std::env::var_os("SQLITE_MMAP_MB").is_some_and(|v| !v.is_empty()) {
        crm_core::db::mmap() as u64
    } else {
        1024 * MIB as u64
    };
    let size = std::fs::metadata(crm_core::db::file_path()).map_or(0, |m| m.len());
    size.min(limit).div_ceil(MIB as u64).to_string()
}

pub fn install(work: Work) -> io::Result<()> {
    oom_first();
    // Можно уменьшить бюджет для диагностики, но нельзя случайно увеличить
    // его выше расчётной доли памяти контейнера.
    let (name, max) = match work {
        Work::Heavy => ("CRM_JOB_MB", 112.),
        Work::Search => ("CRM_SEARCH_MB", 96.),
        // Строки плана предельного размера занимают 30 МБ.
        Work::Import => ("IMPORT_POOL_MEMORY_MB", 128.),
        Work::Copy => ("COPY_POOL_MEMORY_MB", 128.),
        // Перенос держит в памяти указатель контактов всей базы.
        Work::Migrate => ("MIGRATION_MEMORY_MB", 256.),
    };
    let bytes = (crm_core::rate::setting(name, max).min(max) * MIB as f64) as usize;
    // Широкая выдача держит промежуточные множества в SQLite, загрузка — страницы записи.
    let sqlite = bytes
        / match work {
            Work::Heavy => 8,
            Work::Search => 3,
            Work::Import | Work::Copy | Work::Migrate => 4,
        };
    // Карта базы входит в адресное пространство, но не в память расчёта. Пишущим процессам родитель её отключает.
    address_space(bytes + crm_core::db::mmap() as usize)?;
    #[cfg(not(target_os = "linux"))]
    heap::enable(match work {
        Work::Search => bytes / 2,
        _ => bytes * 3 / 4,
    });

    // У SQLite свой аллокатор.
    #[allow(unsafe_code)]
    unsafe {
        rusqlite::ffi::sqlite3_hard_heap_limit64(sqlite as i64);
    }
    Ok(())
}

// При нехватке памяти потеря одного расчёта дешевле перезапуска
// всей CRM. В read-only /proc и на других ОС остаётся выбор ядра.
fn oom_first() {
    #[cfg(target_os = "linux")]
    let _ = std::fs::write("/proc/self/oom_score_adj", "1000");
}

fn address_space(bytes: usize) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let limit = libc::rlimit {
            rlim_cur: bytes as _,
            rlim_max: bytes as _,
        };
        // limit действует до выхода процесса. При отказе ОС запускать работу нельзя.
        #[allow(unsafe_code)]
        if unsafe { libc::setrlimit(libc::RLIMIT_AS, &limit) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = bytes;
    Ok(())
}

/// Процесс картинки (`--image`): без SQLite, но с крупными массивами пикселей.
/// jpeg-js в Node считает до 512 МБ своих массивов; PNG 40 Мп держит раскладку
/// и сжатый вывод разом. Больше 768 МБ не даём и настройкой.
pub fn image() -> io::Result<()> {
    oom_first();
    let mb = crm_core::rate::setting("CRM_IMAGE_MB", 768.).min(768.);
    let bytes = (mb * MIB as f64) as usize;
    address_space(bytes)?;
    #[cfg(not(target_os = "linux"))]
    heap::enable(bytes);
    Ok(())
}

#[cfg(any(test, not(target_os = "linux")))]
#[allow(unsafe_code)]
mod heap {
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        sync::atomic::{AtomicUsize, Ordering::Relaxed},
    };

    struct Budget;
    #[global_allocator]
    static ALLOCATOR: Budget = Budget;
    static LIMIT: AtomicUsize = AtomicUsize::new(usize::MAX);
    static USED: AtomicUsize = AtomicUsize::new(0);

    // Снимок для отдельного тестового процесса без соседних тестов.
    #[cfg(test)]
    static PEAK: AtomicUsize = AtomicUsize::new(0);

    #[cfg(test)]
    pub(crate) fn peak<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let start = USED.load(Relaxed);
        PEAK.store(start, Relaxed);
        let value = f();
        (value, PEAK.load(Relaxed).saturating_sub(start))
    }

    #[cfg(not(target_os = "linux"))]
    pub fn enable(limit: usize) {
        LIMIT.store(limit, Relaxed);
    }

    fn reserve(size: usize) {
        if USED.fetch_add(size, Relaxed).saturating_add(size) > LIMIT.load(Relaxed) {
            // Обработчик ошибки выделения памяти сам может требовать память.
            // Никаких деструкторов и записи в stdout, родитель заметит EOF.
            unsafe { libc::_exit(75) }
        }
        #[cfg(test)]
        PEAK.fetch_max(USED.load(Relaxed), Relaxed);
    }

    // Все указатели и параметры Layout передаём System без изменений.
    // Считаем с первого выделения, иначе освобождение памяти, полученной
    // до enable, привело бы к переполнению счётчика.
    unsafe impl GlobalAlloc for Budget {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            reserve(layout.size());
            let ptr = unsafe { System.alloc(layout) };
            if ptr.is_null() {
                USED.fetch_sub(layout.size(), Relaxed);
            }
            ptr
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) };
            USED.fetch_sub(layout.size(), Relaxed);
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            let extra = size.saturating_sub(layout.size());
            reserve(extra);
            // При переносе старая и новая области живут одновременно.
            // В пике теста считаем обе, учёт USED от этого не меняется.
            #[cfg(test)]
            PEAK.fetch_max(USED.load(Relaxed) + layout.size().min(size), Relaxed);
            let p = unsafe { System.realloc(ptr, layout, size) };
            USED.fetch_sub(
                if p.is_null() {
                    extra
                } else {
                    layout.size().saturating_sub(size)
                },
                Relaxed,
            );
            p
        }
    }
}

#[cfg(test)]
pub(crate) use heap::peak;
