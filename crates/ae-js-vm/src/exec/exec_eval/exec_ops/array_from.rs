//! Spec: ECMA-262 §23.1.2.1 Array.from, §7.4.9 IteratorClose.
//! Native loops have no interpreter frame. Root every local that must
//! survive a callback or a poll, and reload it at its next use.

use super::{CallMode, Fail, Interp, PKey, SYM_ITERATOR, Val};
use crate::exec::safepoint::NativeRoot;

#[derive(Clone, Copy)]
struct Mapper<'gc> {
    function: NativeRoot<'gc>,
    receiver: NativeRoot<'gc>,
}

impl<'gc> Interp<'gc> {
    pub(crate) fn array_from(
        &mut self,
        constructor: Val<'gc>,
        items: Val<'gc>,
        mapfn: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let mapper = if vm.is_undefined(mapfn) {
                None
            } else {
                if !vm.is_callable(mapfn)? {
                    return Err(vm.type_error("Array.from mapfn is not a function"));
                }
                Some(Mapper {
                    function: vm.root_native(mapfn),
                    receiver: vm.root_native(this_arg),
                })
            };
            let constructor = vm.root_native(constructor);
            let source = vm.root_native(items);
            let method = vm.get(items, PKey::Sym(SYM_ITERATOR), items)?;
            if vm.is_nullish(method) {
                vm.array_from_array_like(constructor, source, mapper)
            } else {
                if !vm.is_callable(method)? {
                    return Err(vm.type_error("Array.from target is not iterable"));
                }
                let method = vm.root_native(method);
                vm.array_from_iterator(constructor, source, method, mapper)
            }
        })
    }

    fn array_from_iterator(
        &mut self,
        constructor: NativeRoot<'gc>,
        source: NativeRoot<'gc>,
        method: NativeRoot<'gc>,
        mapper: Option<Mapper<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let output = self.array_from_output(constructor, None)?;
        let iter = self.call_value(method.get(self), source.get(self), &[], CallMode::Call)?;
        if !self.is_object(iter)? {
            return Err(self.type_error("Array.from iterator is not an object"));
        }
        let iterator = self.root_native(iter);
        let next = self.get_str(iter, "next")?;
        let next = self.root_native(next);
        let mut index = 0u64;
        loop {
            self.safepoint_poll()?;
            if index == 9_007_199_254_740_991 {
                let error = self.type_error("Array.from result too long");
                return Err(self.close_array_from(iterator, error));
            }
            let result =
                self.call_value(next.get(self), iterator.get(self), &[], CallMode::Call)?;
            if !self.is_object(result)? {
                return Err(self.type_error("Array.from iterator result is not an object"));
            }
            // The done getter can collect before the value getter. Release
            // this step's result before entering the next iteration.
            let value = self.with_native_roots(|vm| {
                let step = vm.root_native(result);
                let done = vm.get_str(result, "done")?;
                if vm.to_boolean(done)? {
                    return Ok(None);
                }
                vm.get_str(step.get(vm), "value").map(Some)
            })?;
            let Some(value) = value else { break };
            if let Err(error) = self.array_from_define(output, mapper, index, value) {
                return Err(self.close_array_from(iterator, error));
            }
            index += 1;
        }
        self.set_length(output.get(self), index as f64)?;
        Ok(output.get(self))
    }

    fn array_from_array_like(
        &mut self,
        constructor: NativeRoot<'gc>,
        source: NativeRoot<'gc>,
        mapper: Option<Mapper<'gc>>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        let raw = self.get_str(source.get(self), "length")?;
        let length = self.to_length(raw)?;
        let output = self.array_from_output(constructor, Some(length))?;
        for index in 0..length as u64 {
            self.safepoint_poll()?;
            let value = self.get_index64(source.get(self), index)?;
            self.array_from_define(output, mapper, index, value)?;
        }
        self.set_length(output.get(self), length)?;
        Ok(output.get(self))
    }

    fn array_from_output(
        &mut self,
        constructor: NativeRoot<'gc>,
        length: Option<f64>,
    ) -> Result<NativeRoot<'gc>, Fail<'gc>> {
        let output = if self.is_constructor(constructor.get(self))? {
            let args = length.into_iter().map(Val::number).collect();
            self.construct(constructor.get(self), args)?
        } else {
            self.new_array()?
        };
        Ok(self.root_native(output))
    }

    fn array_from_define(
        &mut self,
        output: NativeRoot<'gc>,
        mapper: Option<Mapper<'gc>>,
        index: u64,
        value: Val<'gc>,
    ) -> Result<(), Fail<'gc>> {
        let mapped = match mapper {
            Some(mapper) => self.call_value(
                mapper.function.get(self),
                mapper.receiver.get(self),
                &[value, Val::number(index as f64)],
                CallMode::Call,
            )?,
            None => value,
        };
        self.create_data_index64(output.get(self), index, mapped)
    }

    /// Spec: ECMA-262 §7.4.9. IteratorClose preserves a pending throw
    /// even when the return getter or method throws a second exception.
    fn close_array_from(&mut self, iterator: NativeRoot<'gc>, error: Fail<'gc>) -> Fail<'gc> {
        match error {
            Fail::Throw(value) => {
                let thrown = self.root_native(value);
                let _ = self.iter_close(iterator.get(self));
                Fail::Throw(thrown.get(self))
            }
            Fail::Host(_) => {
                let _ = self.iter_close(iterator.get(self));
                error
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::{Realm, VmError, test_config};
    use ae_gc::{GcConfig, cage::CAGE_CHUNK_SIZE};

    /// Use a single nursery chunk so allocations during the operation force
    /// actual in-eval collections. A second run compares with a larger heap.
    fn check_under_pressure(source: &str, expected: &str) -> Result<(), VmError> {
        let small = GcConfig {
            nursery_semi_space_bytes: CAGE_CHUNK_SIZE,
            ..test_config()
        };
        for config in [small, GcConfig::default()] {
            let mut vm = Realm::with_config(config)?;
            let before = vm.heap_stats().minor_collections;
            let outcome = vm.eval(source)?;
            assert_eq!(outcome.value, expected);
            if config.nursery_semi_space_bytes == CAGE_CHUNK_SIZE {
                assert!(vm.heap_stats().minor_collections > before);
            }
            assert_eq!(vm.eval("Array.from([7], n => n + 2)[0]")?.value, "9");
        }
        Ok(())
    }

    #[test]
    fn native_iterations_poll_without_a_js_loop() -> Result<(), VmError> {
        for length in [256, 512] {
            check_under_pressure(
                &format!(
                    "var a = Array.from({{length:{length}}}, () => ''.padStart(2, '0'));
                     a.length === {length} && a.join('') === '00'.repeat({length})"
                ),
                "true",
            )?;
        }
        Ok(())
    }

    #[test]
    fn array_like_accessors_constructor_and_nested_mapping_refresh_roots() -> Result<(), VmError> {
        check_under_pressure(
            r"
            function pressure() { for (let i=0; i<35; ++i) ('' + i).padStart(6, '0'); }
            var first = {}, receiver = { marker: 7 };
            function Result(n) {
                pressure();
                this.size = n;
                Object.defineProperty(this, 'length', {
                    set(n) { pressure(); this.finalLength = n; }
                });
            }
            var source = {
                get [Symbol.iterator]() { pressure(); return undefined; },
                get length() { pressure(); return 2; },
                get 0() { pressure(); return first; },
                get 1() { pressure(); return { x: 9 }; }
            };
            var a = Array.from.call(Result, source, function(v, i) {
                var nested = Array.from({length: 24}, (_, k) => ({k}));
                pressure();
                return {v, i, receiver:this, nested:nested[23].k};
            }, receiver);
            [a.size, a.finalLength, a[0].i, a[0].v === first,
             a[1].v.x, a[1].receiver === receiver, a[1].nested].join('|')
            ",
            "2|2|0|true|9|true|23",
        )
    }

    #[test]
    fn nested_array_from_in_map_accessors_and_callbacks_refreshes_receivers() -> Result<(), VmError>
    {
        check_under_pressure(
            r"
            function pressure() {
                return Array.from({length:64}, (_, i) => ('' + i).padStart(3, '0'))[63];
            }
            var lengths = 0, reads = 0, calls = 0, first = {}, receiver = {};
            var source = {
                get length() { lengths++; pressure(); return 3; },
                get 0() { reads++; pressure(); return first; },
                get 2() { reads++; pressure(); return 'last'; }
            };
            var result = Array.prototype.map.call(source, function(v, i, obj) {
                var pad = pressure();
                if (this === receiver && obj === source) calls++;
                return {v, i, pad};
            }, receiver);
            [lengths, reads, calls, result.length, 1 in result, result[0].v === first,
             result[2].v, result[2].i, result[2].pad].join('|')
            ",
            "1|2|2|3|false|true|last|2|063",
        )
    }

    #[test]
    fn nested_array_from_in_map_species_preserves_custom_result_and_abrupt_completion()
    -> Result<(), VmError> {
        check_under_pressure(
            r"
            function pressure() {
                return Array.from({length:64}, (_, i) => ('' + i).padStart(3, '0'))[63];
            }
            var writes = 0, marker = {}, closed = 0, caught = 0, calls = 0;
            function Result(length) {
                pressure();
                this.size = length;
                Object.defineProperty(this, 'length', {set(v) { writes++; }});
            }
            var source = [1,2,3];
            Object.defineProperty(source, 'constructor', {
                get() {
                    pressure();
                    return {get [Symbol.species]() { pressure(); return Result; }};
                }
            });
            var result = source.map((v, i) => ({v, pad:pressure()}));
            try {
                source.map((v, i) => {
                    calls++;
                    pressure();
                    return Array.from({
                        [Symbol.iterator]() {
                            return {
                                next() { return {value: v, done:false}; },
                                return() { pressure(); closed++; return {}; }
                            };
                        }
                    }, () => { throw marker; });
                });
            } catch(e) {
                if (e === marker) caught++;
            }
            [result instanceof Result, result.size, result[2].v, result[0].pad,
             writes, closed, caught, calls, source.map(v => v)[1]].join('|')
            ",
            "true|3|3|063|0|1|1|1|2",
        )
    }

    #[test]
    fn array_like_length_conversion_and_map_has_traps_can_collect() -> Result<(), VmError> {
        check_under_pressure(
            r"
            function pressure() {
                return Array.from({length:64}, (_, i) => ('' + i).padStart(3, '0'))[63];
            }
            var coercions = 0, checks = 0;
            var source = new Proxy({
                get length() {
                    return {
                        n: 3,
                        get [Symbol.toPrimitive]() { pressure(); return undefined; },
                        get valueOf() { pressure(); return function() { pressure(); return this; }; },
                        get toString() {
                            pressure();
                            return function() { pressure(); coercions++; return String(this.n); };
                        }
                    };
                },
                0: 'a', 2: 'b'
            }, {
                get has() {
                    pressure();
                    return (target, key) => { pressure(); checks++; return key in target; };
                }
            });
            var from = Array.from(source);
            var mapped = Array.prototype.map.call(source, s => s + '!');
            [coercions, checks, from.length, from[0], from[2], mapped.length, mapped[0],
             1 in mapped, mapped[2]].join('|')
            ",
            "2|3|3|a|b|3|a!|false|b!",
        )
    }

    #[test]
    fn nested_array_from_in_callable_proxy_getters_preserves_arguments() -> Result<(), VmError> {
        check_under_pressure(
            r"
            function pressure() {
                return Array.from({length:64}, (_, i) => ('' + i).padStart(3, '0'))[63];
            }
            var input = {}, receiver = {}, source = [input], seen = 0;
            var species = new Proxy(function() {}, {
                get construct() {
                    pressure();
                    return (target, args, newTarget) => ({size:args[0], ok:newTarget === species});
                }
            });
            source.constructor = {[Symbol.species]:species};
            var mapper = new Proxy(function() {}, {
                get apply() {
                    pressure();
                    return (target, self, args) => {
                        if (self === receiver && args[0] === input && args[2] === source) seen++;
                        return args[0];
                    };
                }
            });
            var result = source.map(mapper, receiver);
            [seen, result.ok, result.size, result[0] === input].join('|')
            ",
            "1|true|1|true",
        )
    }

    #[test]
    fn proxy_trap_getters_and_bodies_refresh_operands() -> Result<(), VmError> {
        check_under_pressure(
            r"
            function pressure() { for (let i=0; i<45; ++i) ('' + i).padStart(6, '0'); }
            var original = {}, matched = 0, defined = 0, assigned = 0;
            var src = new Proxy({length: 2, 0: original, 1: {}}, {
                get get() {
                    pressure();
                    return (target, key, receiver) => {
                        pressure();
                        if (receiver === src) matched++;
                        return target[key];
                    };
                }
            });
            function Result() {
                return new Proxy({}, {
                    get defineProperty() {
                        pressure();
                        return (target, key, desc) => {
                            pressure();
                            defined++;
                            target[key] = desc.value;
                            return true;
                        };
                    },
                    get set() {
                        pressure();
                        return (target, key, value, receiver) => {
                            pressure();
                            assigned++;
                            target[key] = value;
                            return true;
                        };
                    }
                });
            }
            var result = Array.from.call(Result, src, (v, i) => ({v, i}));
            [matched, defined, assigned, result[0].v === original,
             result[1].i, result.length].join('|')
            ",
            "4|2|1|true|1|2",
        )
    }

    #[test]
    fn iterable_caches_next_and_keeps_intermediate_results_live() -> Result<(), VmError> {
        check_under_pressure(
            r"
            function pressure() { for (let i=0; i<35; ++i) ('' + i).padStart(6, '0'); }
            var order = '', original = {};
            function Result() { pressure(); this.argc = arguments.length; }
            var a = Array.from.call(Result, {
                get [Symbol.iterator]() {
                    pressure();
                    return function() {
                        let n = 0;
                        return {
                            get next() {
                                pressure(); order += 'N';
                                return function() {
                                    pressure(); const i = n++;
                                    return {
                                        get done() { pressure(); order += 'd'; return i === 2; },
                                        get value() { pressure(); order += 'v'; return i ? 7 : original; }
                                    };
                                };
                            }
                        };
                    };
                }
            }, function(v, k) { pressure(); order += k; return v; });
            [order, a.argc, a.length, a[0] === original, a[1]].join('|')
            ",
            "Ndv0dv1d|0|2|true|7",
        )
    }

    #[test]
    fn iterator_close_keeps_the_original_throw_across_collection() -> Result<(), VmError> {
        check_under_pressure(
            r"
            var marker, closed = 0, caught = 0, receiver = 0;
            function pressure() { for (let i=0; i<35; ++i) ('' + i).padStart(6, '0'); }
            var source = {
                [Symbol.iterator]() {
                    return {
                        id: 7,
                        next() { return {done:false, value:1}; },
                        get return() {
                            pressure();
                            return function() {
                                pressure();
                                closed++;
                                receiver += this.id;
                                throw new Error('close');
                            };
                        }
                    };
                }
            };
            try {
                Array.from(source, () => { marker = { x: 1 }; throw marker; });
            } catch(e) {
                if (e === marker && e.x === 1) caught++;
            }
            function Locked() { Object.defineProperty(this, '0', {value:1}); }
            try {
                Array.from.call(Locked, source);
            } catch(e) {
                if (e instanceof TypeError) caught++;
            }
            [caught, closed, receiver].join('|')
            ",
            "2|2|14",
        )
    }
}
