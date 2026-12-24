fn need_sync<T: Sync>(_: &T) {}

fn main() {
    let mut iso = robigo_rtcore::OwnedIsolate::new();
    if let Ok(w) = robigo_rtcore::clib::env_writer(iso.cx()) {
        need_sync(&w);
    }
}
