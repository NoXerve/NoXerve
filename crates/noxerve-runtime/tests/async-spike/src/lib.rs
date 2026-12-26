//! The guest of the async spike: `work.run` awaits `host.wait`, so the
//! host can hold several calls of `run` inside one instance at once.

wit_bindgen::generate!({ path: "wit", world: "spike" });

struct Spike;

impl exports::spike::calls::work::Guest for Spike {
    async fn run(tag: u32) -> u32 {
        spike::calls::host::wait(tag).await * 10 + 1
    }
}

export!(Spike);
