use robigo_rtcore::OwnedIsolate;

fn exchange<T>(a: &mut T, b: &mut T) {
    std::mem::swap(a, b)
}

fn main() {
    let mut a = OwnedIsolate::new();
    let mut b = OwnedIsolate::new();
    a.cx().call_out(|re| re.enter(|callback| exchange(callback, b.cx())));

    let ca = a.cx();
    exchange(ca, b.cx());
    drop(b);
    let _ = ca.nil();
}
