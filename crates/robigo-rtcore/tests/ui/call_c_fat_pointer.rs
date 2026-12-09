// A native callee's parameters and result are one C word each (`CWord`,
// Sol's W4c review, S1): a pointer to a slice or a trait object is two
// words, so a callee that takes or returns one is no `CFn` and `Cx::call_c`
// refuses it.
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
