//! Additional tests for the fixed-capacity Recorder and the host-side
//! Accounting stream: prefix retention on overflow, duplicate/unknown
//! allocation handling, and loss accounting.
use atto_profiler::accounting::{Accounting, Error};
use atto_profiler::{Event, Recorder, Scope};

#[test]
fn recorder_retains_prefix_and_counts_drops_once_full() {
    let mut r: Recorder<2> = Recorder::new();
    assert!(r.record(Event::CpuSample {
        scope: Scope::Guest,
        site: 1
    }));
    assert!(r.record(Event::Alloc {
        id: 7,
        bytes: 16,
        site: 2
    }));
    assert!(
        !r.record(Event::Free { id: 7 }),
        "third event must be dropped"
    );
    assert!(!r.record(Event::Free { id: 7 }));
    assert_eq!(r.dropped(), 2);
    let events: Vec<Event> = r.events().collect();
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        Event::CpuSample {
            scope: Scope::Guest,
            site: 1
        }
    ));
}

#[test]
fn zero_capacity_recorder_drops_everything() {
    let mut r: Recorder<0> = Recorder::new();
    assert!(!r.record(Event::Free { id: 1 }));
    assert_eq!(r.dropped(), 1);
    assert_eq!(r.events().count(), 0);
}

#[test]
fn accounting_tracks_live_peak_and_allocated_totals() {
    let mut a = Accounting::new();
    a.apply(Event::Alloc {
        id: 1,
        bytes: 10,
        site: 1,
    })
    .unwrap();
    a.apply(Event::Alloc {
        id: 2,
        bytes: 30,
        site: 1,
    })
    .unwrap();
    assert_eq!(a.allocation_totals(), Some((40, 40, 40)));
    a.apply(Event::Free { id: 1 }).unwrap();
    assert_eq!(
        a.allocation_totals(),
        Some((30, 40, 40)),
        "peak must survive frees"
    );
    assert!(a.stream_valid());
}

#[test]
fn accounting_rejects_duplicate_alloc_and_unknown_free_and_poisons_stream() {
    let mut a = Accounting::new();
    a.apply(Event::Alloc {
        id: 1,
        bytes: 8,
        site: 1,
    })
    .unwrap();
    assert_eq!(
        a.apply(Event::Alloc {
            id: 1,
            bytes: 8,
            site: 1
        }),
        Err(Error::DuplicateAllocation)
    );
    assert!(!a.stream_valid());
    assert_eq!(a.allocation_totals(), None);
    assert_eq!(a.apply(Event::Free { id: 1 }), Err(Error::InvalidStream));

    let mut b = Accounting::new();
    assert_eq!(b.apply(Event::Free { id: 99 }), Err(Error::UnknownFree));
}

#[test]
fn accounting_counts_samples_per_scope_and_site() {
    let mut a = Accounting::new();
    a.apply(Event::CpuSample {
        scope: Scope::Guest,
        site: 5,
    })
    .unwrap();
    a.apply(Event::CpuSample {
        scope: Scope::Guest,
        site: 5,
    })
    .unwrap();
    a.apply(Event::CpuSample {
        scope: Scope::Host,
        site: 5,
    })
    .unwrap();
    assert_eq!(a.observed_samples(Scope::Guest, 5), 2);
    assert_eq!(a.observed_samples(Scope::Host, 5), 1);
    assert_eq!(a.observed_samples(Scope::Kernel, 5), 0);
}

#[test]
fn mark_loss_invalidates_totals() {
    let mut a = Accounting::new();
    a.apply(Event::Alloc {
        id: 1,
        bytes: 8,
        site: 1,
    })
    .unwrap();
    a.mark_loss(1);
    assert!(!a.stream_valid());
    assert_eq!(a.allocation_totals(), None);
}
