//! `tango-acp`: the adapter as its own binary. The loop itself is the library's
//! [`tango_acp::serve_stdio`], so `tango acp` and this binary cannot drift apart.
fn main() {
    std::process::exit(tango_acp::serve_stdio());
}
