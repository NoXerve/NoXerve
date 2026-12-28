//! # 13. Idempotent payment, and a saga across two services
//!
//! **Problem.** A shop service takes an order: it reserves the item, has a
//! payment service charge the customer, then confirms. If the charge is
//! declined, it releases the item. Any worker of either service may crash
//! between two steps, and any call may be repeated.
//!
//! **Property.** Every order ends either confirmed (item reserved, card
//! charged once) or compensated (item released, card not charged), never
//! in between, and no card is ever charged twice for one order.
//!
//! **Solution.**
//!
//! - **Payment** (`org.example.challenges.pay`): `pay.charge(order,
//!   amount)` takes the order id as its effect key. The bank, outside the
//!   group, takes each order's charge once; the service then records the
//!   receipt. Calling it again does nothing more, so the function is
//!   `idempotent`.
//! - **Shop** (`org.example.challenges.shop`): each order is a saga whose
//!   step is a `register` value, moved forward by compare-and-set only, so
//!   two workers driving one order agree on its step. The stock of an item
//!   is a register holding the orders that reserved it, so reserving and
//!   releasing are idempotent too. Open orders are listed in a `map`, and
//!   the worker that placement ranks first for an order drives it, when it
//!   is placed and whenever the view changes: a crashed worker's orders
//!   are finished by another. An order that ends is listed with the step
//!   it ended at in another `map`, [`ENDED`], whose watch tells a client
//!   how its order ended.
//! - **Between the services**, a shop worker is a client of the payment
//!   service: it connects to the addresses it was given.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use noxerve_runtime::client::{Client, Connect, Options};
use noxerve_runtime::watch::Change;
use noxerve_runtime::{
    Event, Failure, FailureKind, Functions, Law, Reply, Store, Swap, Value, Worker, WorkerBuilder,
};

use crate::values::{field, int, record, text};

/// The payment service.
pub const PAY: &str = "org.example.challenges.pay";
/// The shop service.
pub const SHOP: &str = "org.example.challenges.shop";
/// The map of the orders that ended, each with the step it ended at.
pub const ENDED: &str = "ended";

/// A bank outside both groups: takes each order's charge once.
#[derive(Debug, Default)]
pub struct Bank {
    /// Each customer's balance.
    pub balance: BTreeMap<String, i64>,
    /// Charges taken, by order.
    pub charged: BTreeMap<String, i64>,
    /// Charges offered again for an order already charged.
    pub repeats: usize,
}

/// Declares a payment worker that charges through `bank`.
pub fn declare_pay(b: WorkerBuilder, bank: Arc<Mutex<Bank>>) -> WorkerBuilder {
    b.map("receipts").functions(Functions::new().add_with(
        "pay.charge",
        // Once in effect per order, by the bank's effect key: so it may be
        // repeated, which the law says.
        Law::Idempotent,
        move |req| {
            let bank = bank.clone();
            async move {
                let (order, customer, amount) = (req.text(0)?, req.text(1)?, req.int(2)?);
                let paid = {
                    let mut bank = bank.lock().expect("bank lock");
                    if bank.charged.contains_key(order) {
                        bank.repeats += 1;
                        true
                    } else if bank.balance.get(customer).copied().unwrap_or(0) >= amount {
                        *bank.balance.entry(customer.to_string()).or_default() -= amount;
                        bank.charged.insert(order.to_string(), amount);
                        true
                    } else {
                        false
                    }
                };
                if paid {
                    req.worker
                        .map("receipts")?
                        .put(order.as_bytes(), &Value::Int(amount), vec![])
                        .await?;
                }
                Ok(Reply::new(Value::Bool(paid)))
            }
        },
    ))
}

/// Where the payment service can be reached, and a step to stop after, to
/// let a test crash a shop worker in the middle of an order.
#[derive(Clone, Default)]
pub struct Shop {
    /// Addresses of payment workers.
    pub pay: Vec<String>,
    /// Stop driving an order once it reaches this step.
    pub stop_at: Arc<Mutex<Option<String>>>,
}

/// Declares a shop worker.
pub fn declare_shop(b: WorkerBuilder, shop: Shop) -> WorkerBuilder {
    b.register("sagas")
        .register("stock")
        .map("open")
        .map(ENDED)
        .functions(Functions::new().add("shop.order", move |req| {
            let shop = shop.clone();
            async move {
                let order = Order {
                    id: req.text(0)?.to_string(),
                    item: req.text(1)?.to_string(),
                    customer: req.text(2)?.to_string(),
                    amount: req.int(3)?,
                };
                place(&req.worker, &order).await?;
                let step = drive(&req.worker, &shop, &order.id).await?;
                Ok(Reply::new(Value::Text(step)))
            }
        }))
}

/// An order.
#[derive(Clone, Debug)]
pub struct Order {
    /// Its id: the saga's key and the payment's effect key.
    pub id: String,
    /// The item it buys.
    pub item: String,
    /// Who pays.
    pub customer: String,
    /// How much.
    pub amount: i64,
}

/// Puts `count` of `item` in stock, through `worker`.
pub async fn stock(worker: &Worker, item: &str, count: i64) -> Result<(), Failure> {
    let v = record([
        ("count", Value::Int(count)),
        ("orders", Value::List(vec![])),
    ]);
    worker
        .register("stock")?
        .put(item.as_bytes(), &v, vec![])
        .await
}

/// How many of `item` are left, and the orders that reserved one.
pub async fn stock_of(worker: &Worker, item: &str) -> Result<(i64, BTreeSet<String>), Failure> {
    let r = worker.register("stock")?.get(item.as_bytes()).await?;
    let v = r
        .ok_or_else(|| Failure::new(FailureKind::NotFound, item.to_string()))?
        .value;
    Ok((int(field(&v, "count")?)?, orders(&v)?))
}

fn orders(v: &Value) -> Result<BTreeSet<String>, Failure> {
    match field(v, "orders")? {
        Value::List(l) => l.iter().map(|o| text(o).map(str::to_string)).collect(),
        other => Err(crate::values::invalid("orders", other)),
    }
}

/// The step order `id` is at.
pub async fn step(worker: &Worker, id: &str) -> Result<Option<String>, Failure> {
    match worker.register("sagas")?.get(id.as_bytes()).await? {
        Some(r) => Ok(Some(text(field(&r.value, "step")?)?.to_string())),
        None => Ok(None),
    }
}

/// Records order `order` as open, and starts its saga.
async fn place(worker: &Worker, order: &Order) -> Result<(), Failure> {
    let v = record([
        ("item", Value::Text(order.item.clone())),
        ("customer", Value::Text(order.customer.clone())),
        ("amount", Value::Int(order.amount)),
        ("step", Value::Text("placed".into())),
    ]);
    worker
        .map("open")?
        .put(order.id.as_bytes(), &v, vec![])
        .await?;
    let sagas = worker.register("sagas")?;
    match sagas
        .compare_and_set(order.id.as_bytes(), None, Some(&v), vec![])
        .await?
    {
        Swap::Done | Swap::Found(Some(_)) => Ok(()),
        Swap::Found(None) => Err(Failure::new(FailureKind::Failed, "no saga")),
    }
}

/// Moves order `id` forward until it is confirmed or compensated, or
/// reaches the step the shop stops at; returns the step it is at.
pub async fn drive(worker: &Worker, shop: &Shop, id: &str) -> Result<String, Failure> {
    let sagas = worker.register("sagas")?;
    loop {
        let saga = sagas
            .get(id.as_bytes())
            .await?
            .ok_or_else(|| Failure::new(FailureKind::NotFound, id.to_string()))?
            .value;
        let now = text(field(&saga, "step")?)?.to_string();
        if shop.stop_at.lock().expect("stop lock").as_deref() == Some(now.as_str()) {
            return Ok(now);
        }
        let item = text(field(&saga, "item")?)?;
        let next = match now.as_str() {
            "placed" => match reserve(worker, item, id, true).await? {
                true => "reserved",
                false => "sold-out",
            },
            "reserved" => {
                let (customer, amount) = (
                    text(field(&saga, "customer")?)?,
                    int(field(&saga, "amount")?)?,
                );
                match charge(shop, id, customer, amount).await? {
                    true => "charged",
                    false => "declined",
                }
            }
            "charged" => "confirmed",
            "declined" => {
                reserve(worker, item, id, false).await?;
                "compensated"
            }
            _ => {
                worker
                    .map(ENDED)?
                    .put(id.as_bytes(), &Value::Text(now.clone()), vec![])
                    .await?;
                worker.map("open")?.remove(id.as_bytes()).await?;
                return Ok(now);
            }
        };
        let mut moved = saga.clone();
        if let Value::Map(m) = &mut moved {
            m.insert("step".into(), Value::Text(next.into()));
        }
        // Moves on only from the step read: a worker that drives the same
        // order at the same time moves it once.
        sagas
            .compare_and_set(id.as_bytes(), Some(&saga), Some(&moved), vec![])
            .await?;
    }
}

/// Reserves one `item` for `order` (`take`), or releases it; doing either
/// twice changes nothing. Whether the order holds one now.
async fn reserve(worker: &Worker, item: &str, order: &str, take: bool) -> Result<bool, Failure> {
    let stock: Store = worker.register("stock")?;
    let mut current = stock.get(item.as_bytes()).await?.map(|r| r.value);
    loop {
        let v = current
            .clone()
            .ok_or_else(|| Failure::new(FailureKind::NotFound, item))?;
        let (count, mut orders) = (int(field(&v, "count")?)?, orders(&v)?);
        let holds = orders.contains(order);
        let count = match (take, holds) {
            (true, true) | (false, false) => return Ok(holds),
            (true, false) if count == 0 => return Ok(false),
            (true, false) => {
                orders.insert(order.to_string());
                count - 1
            }
            (false, true) => {
                orders.remove(order);
                count + 1
            }
        };
        let new = record([
            ("count", Value::Int(count)),
            (
                "orders",
                Value::List(orders.into_iter().map(Value::Text).collect()),
            ),
        ]);
        match stock
            .compare_and_set(item.as_bytes(), Some(&v), Some(&new), vec![])
            .await?
        {
            Swap::Done => return Ok(take),
            Swap::Found(found) => current = found.map(|r| r.value),
        }
    }
}

/// Charges `customer` for `order` through any payment worker that answers.
async fn charge(shop: &Shop, order: &str, customer: &str, amount: i64) -> Result<bool, Failure> {
    let args = vec![
        Value::Text(order.into()),
        Value::Text(customer.into()),
        Value::Int(amount),
    ];
    let options = Options {
        any: true,
        idempotent: true,
        ..Options::default()
    };
    let mut last = Failure::new(FailureKind::Unavailable, "no payment worker");
    for addr in &shop.pay {
        let Ok(mut client) = Client::connect(addr, &Connect::default()).await else {
            continue;
        };
        let answer = client
            .call_with("pay.charge", args.clone(), &[], &options)
            .await;
        client.close().await;
        match answer {
            Ok(r) => return Ok(r.value == Value::Bool(true)),
            Err(e) => last = Failure::new(FailureKind::Unavailable, e.to_string()),
        }
    }
    Err(last)
}

/// Drives the open orders `worker` is responsible for, as they are placed
/// and whenever the view changes, until the worker stops.
pub fn recover(worker: Worker, shop: Shop) -> Result<tokio::task::JoinHandle<()>, Failure> {
    let mut watch = worker.map("open")?.watch(b"", None)?;
    let mut events = worker.events();
    Ok(tokio::spawn(async move {
        let mut open = BTreeSet::new();
        loop {
            tokio::select! {
                batch = watch.next() => {
                    let Some(batch) = batch else { return };
                    for change in batch.changes {
                        match change {
                            Change::Put { key, .. } => open.insert(key),
                            Change::Removed { key } => open.remove(&key),
                        };
                    }
                }
                event = events.recv() => match event {
                    Ok(Event::ViewChanged(_)) => {}
                    Ok(_) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => return,
                },
            }
            for id in &open {
                if worker.place(id, 1).first() == Some(&worker.id()) {
                    let _ = drive(&worker, &shop, &String::from_utf8_lossy(id)).await;
                }
            }
        }
    }))
}
