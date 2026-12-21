use super::*;

pub(super) trait Lease {
    fn enable(&mut self) -> Result<()>;
    fn restore(&mut self) -> GateRestoration;
    fn child(&mut self, _pid: u32) {}
}
