// Every worker runs the hooks, so they read, as a call to every worker
// does. A hook that takes `&mut self`, or no receiver, does not compile.
struct Shop;

#[noxerve::service]
impl Shop {
    #[start]
    async fn start(&mut self) -> noxerve::Result<()> {
        Ok(())
    }

    #[stop]
    fn stop() {}

    pub fn price(&self, item: String) -> u64 {
        item.len() as u64
    }
}

fn main() {}
