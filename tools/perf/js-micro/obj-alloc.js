function bench(n) {
  const ring = [
    { x: 0, y: 0, z: 0 },
    { x: 0, y: 0, z: 0 },
    { x: 0, y: 0, z: 0 },
    { x: 0, y: 0, z: 0 },
  ];
  let acc = 0;
  for (let i = 0; i < n; i++) {
    const obj = { x: i, y: i + 1, z: i ^ 3 };
    ring[i & 3] = obj;
    acc = (acc + ring[(i + 1) & 3].x + obj.y) | 0;
  }
  return acc;
}
