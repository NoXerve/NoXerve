// An interface written in WIT first, whose functions have the names of the
// view's primitives, `state`, `invoke` and `manage`, and of the names the
// SDK gives its own items on the view, `view` and `start`. Each keeps its
// name, and each export runs the Rust function of its name. The service's
// own functions come first on `self`, as Rust resolves a type's own method
// before a trait's, so `self.invoke(..)` is a typed call of `invoke`, and
// the primitives are reached through their trait, `noxerve::View`.
use noxerve::View;
use noxerve::calls::Call;
use noxerve::law::{Changes, Reads};
use noxerve::{Payload, Value};

#[noxerve::service]
struct Shell;

#[noxerve::service(wit = "example:names/shell@0.1.0")]
impl Shell {
    pub fn state(&self, session: String) -> String {
        format!("state of {session}")
    }

    pub fn invoke(&mut self, command: String) -> String {
        format!("ran {command}")
    }

    pub fn manage(&mut self, session: String, stop: bool) -> u32 {
        session.len() as u32 + u32::from(stop)
    }

    pub fn view(&self, session: String) -> String {
        format!("view of {session}")
    }

    pub fn start(&self, session: String) -> String {
        format!("started {session}")
    }

    pub async fn relay(&mut self, command: String) -> noxerve::Result<String> {
        // The service's own functions, as typed calls.
        let ran: Call<'_, Changes, String> = self.invoke(command.clone());
        let seen: Call<'_, Reads, String> = self.state(command.clone());
        // The view's primitives, through their trait.
        let sessions = View::state(self, "sessions")?;
        sessions.put(&command, &Value::Text(seen.await?))?;
        let _ = View::manage(self).status()?;
        let callable = noxerve::callables::new(async |args| Ok(args));
        let args = Payload::encode(&Value::Text(command))?;
        let _ = View::invoke(self, &callable, args).await?;
        ran.await
    }

    // A hook, whose own name on the view meets no function's.
    #[start]
    async fn warm(&self) -> noxerve::Result<()> {
        Ok(())
    }
}

fn main() {
    use exports::example::names::shell::Guest;

    assert_eq!(<__ShellExports as Guest>::state("a".into()), "state of a");
    assert_eq!(<__ShellExports as Guest>::invoke("ls".into()), "ran ls");
    assert_eq!(<__ShellExports as Guest>::manage("ab".into(), true), 3);
    assert_eq!(<__ShellExports as Guest>::view("a".into()), "view of a");
    assert_eq!(<__ShellExports as Guest>::start("a".into()), "started a");
}
