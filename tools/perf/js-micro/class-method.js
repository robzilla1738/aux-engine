class Accumulator {
  constructor(base) {
    this.value = base;
  }
  add(x) {
    return (this.value + x) | 0;
  }
  mix(x) {
    return (this.value ^ (x * 3)) | 0;
  }
}

function bench(n) {
  const pair = [new Accumulator(7), new Accumulator(13)];
  let acc = 0;
  for (let i = 0; i < n; i++) {
    const inst = pair[i & 1];
    acc = (acc + inst.add(i) + inst.mix(i)) | 0;
  }
  return acc;
}
