// polydb-tui 데모 데이터 (MongoDB). 컨테이너를 처음 만들 때 mongosh로 한 번만 실행된다.
const demo = db.getSiblingDB("polydb_dev");

const kim = ObjectId();
const lee = ObjectId();

demo.users.insertMany([
  {
    _id: kim,
    name: "kim",
    age: 28,
    email: "kim@example.com",
    profile: { city: "Seoul", tags: ["admin", "dev"], address: { zip: "04524" } },
    joined: ISODate("2024-01-02T03:04:05Z"),
    balance: NumberDecimal("1234.50"),
  },
  {
    _id: lee,
    name: "lee",
    age: 34,
    manager: kim,
    profile: { city: "Busan", tags: [] },
    joined: ISODate("2025-06-30T12:00:00Z"),
    balance: NumberDecimal("0.00"),
  },
  { name: "park", age: NumberLong(41), active: false, nickname: null },
]);

demo.orders.insertMany([
  {
    user: kim,
    items: [
      { sku: "A-100", qty: 2, price: NumberDecimal("4500.00") },
      { sku: "B-200", qty: 1, price: NumberDecimal("3000.00") },
    ],
    status: "paid",
    ordered_at: ISODate("2026-01-05T09:30:00Z"),
  },
  {
    user: lee,
    items: [{ sku: "C-300", qty: 10, price: NumberDecimal("9900.00") }],
    status: "pending",
    ordered_at: ISODate("2026-03-20T18:45:00Z"),
  },
]);

demo.users.createIndex({ email: 1 }, { unique: true, sparse: true });
