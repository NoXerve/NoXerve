//! The saga across two services: every order ends confirmed or
//! compensated, and no card is charged twice, though a shop worker crashes
//! in the middle of an order and payments are repeated.
#![cfg(unix)]

use std::sync::{Arc, Mutex};

use noxerve_example_challenges::cluster::{Cluster, on_watch};
use noxerve_example_challenges::saga::{self, Bank, Shop};
use noxerve_runtime::Value;

#[tokio::test(flavor = "multi_thread")]
async fn orders_end_confirmed_or_compensated_and_charge_once() {
    let bank = Arc::new(Mutex::new(Bank::default()));
    bank.lock().unwrap().balance.insert("ada".into(), 100);
    let b = bank.clone();
    let pay = Cluster::start(saga::PAY, 3, true, move |w, _| {
        saga::declare_pay(w, b.clone())
    })
    .await;
    let shop = Shop {
        pay: (0..3).map(|i| pay.worker(i).addrs()[0].clone()).collect(),
        ..Shop::default()
    };
    let s = shop.clone();
    let mut c = Cluster::start(saga::SHOP, 3, true, move |w, _| {
        saga::declare_shop(w, s.clone())
    })
    .await;
    for i in 0..3 {
        saga::recover(c.worker(i).clone(), shop.clone()).unwrap();
    }
    saga::stock(c.worker(0), "lamp", 2).await.unwrap();

    let order = |c: &Cluster, id: &str, amount: i64| {
        let w = c.worker(0).clone();
        let args = vec![
            Value::Text(id.into()),
            Value::Text("lamp".into()),
            Value::Text("ada".into()),
            Value::Int(amount),
        ];
        let id = id.to_string();
        async move {
            let r = w
                .call_key(id.as_bytes(), "shop.order", args, vec![])
                .await
                .unwrap();
            match r.value {
                Value::Text(step) => step,
                other => panic!("{other:?}"),
            }
        }
    };

    // An order that goes through, and one the bank declines.
    assert_eq!(order(&c, "o1", 30).await, "confirmed");
    assert_eq!(order(&c, "o2", 500).await, "compensated");

    // An order whose shop worker crashes once the card is charged: another
    // worker finishes it, and the card is charged once.
    *shop.stop_at.lock().unwrap() = Some("charged".into());
    assert_eq!(order(&c, "o3", 20).await, "charged");
    let driver = c.index_of(c.worker(0).place(b"o3", 1)[0]).unwrap();
    c.crash(driver).await;
    *shop.stop_at.lock().unwrap() = None;
    // The order ends confirmed, as a client that watches the ended orders
    // learns.
    let alive = c.live()[0];
    let mut ended = c
        .worker(alive)
        .map(saga::ENDED)
        .unwrap()
        .watch(b"o3", None)
        .unwrap();
    let seen = on_watch("another worker to end o3", &mut ended, |seen| {
        seen.entries.contains_key(b"o3".as_slice())
    })
    .await;
    assert_eq!(
        seen.entries[b"o3".as_slice()],
        Value::Text("confirmed".into())
    );
    assert_eq!(
        saga::step(c.worker(alive), "o3").await.unwrap().as_deref(),
        Some("confirmed")
    );

    // Payments repeated by hand: the bank takes each order's charge once.
    let client_args = |id: &str| {
        vec![
            Value::Text(id.into()),
            Value::Text("ada".into()),
            Value::Int(20),
        ]
    };
    for _ in 0..3 {
        pay.worker(1)
            .call_any("pay.charge", client_args("o3"), vec![])
            .await
            .unwrap();
    }

    {
        let bank = bank.lock().unwrap();
        assert_eq!(bank.charged.len(), 2, "{:?}", bank.charged);
        assert_eq!(bank.charged["o1"], 30);
        assert_eq!(bank.charged["o3"], 20);
        assert_eq!(bank.balance["ada"], 50);
        assert!(bank.repeats >= 3);
    }
    let (left, holders) = saga::stock_of(c.worker(alive), "lamp").await.unwrap();
    assert_eq!(left, 0);
    assert_eq!(holders.into_iter().collect::<Vec<_>>(), ["o1", "o3"]);
}
