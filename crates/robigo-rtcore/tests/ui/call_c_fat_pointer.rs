use robigo_rtcore::{CFn, CWord};

fn word<T: CWord>() {}
fn callee<F: CFn<1>>() {}

fn main() {
    word::<*const u8>();
    word::<*const [u8]>();
    word::<*mut dyn std::any::Any>();
    callee::<unsafe extern "C" fn(*const [u8])>();
    callee::<unsafe extern "C" fn(*const u8) -> *const str>();
}
