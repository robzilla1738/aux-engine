//! Spec: ECMA-262 §23.1.3.21 Array.prototype.map.

use super::{CallMode, Fail, Interp, Val};

impl<'gc> Interp<'gc> {
    /// LengthOfArrayLike is observed once. Keep both callback operands
    /// rooted before the length getter or a species constructor can reenter.
    pub(crate) fn array_map(
        &mut self,
        this: Val<'gc>,
        callback: Val<'gc>,
        this_arg: Val<'gc>,
    ) -> Result<Val<'gc>, Fail<'gc>> {
        self.with_native_roots(|vm| {
            let source = vm.to_object(this)?;
            let source = vm.root_native(source);
            let callback = vm.root_native(callback);
            let receiver = vm.root_native(this_arg);
            let raw = vm.length_of(source.get(vm))?;
            let length = vm.to_length(Val::number(raw))?;
            if !vm.is_callable(callback.get(vm))? {
                return Err(vm.type_error("Array.prototype.map callback is not a function"));
            }
            let output = vm.array_species_create(source.get(vm), length)?;
            let output = vm.root_native(output);
            let mut index = 0u64;
            while index < length as u64 {
                vm.safepoint_poll()?;
                if let Some(jumped) = vm.sparse_jump_fwd64(source.get(vm), index)? {
                    if jumped >= length as u64 {
                        break;
                    }
                    index = jumped;
                }
                if vm.has_index64(source.get(vm), index)? {
                    let value = vm.get_index64(source.get(vm), index)?;
                    let mapped = vm.call_value(
                        callback.get(vm),
                        receiver.get(vm),
                        &[value, Val::number(index as f64), source.get(vm)],
                        CallMode::Call,
                    )?;
                    vm.create_data_index64(output.get(vm), index, mapped)?;
                }
                index += 1;
            }
            // ArraySpeciesCreate already supplied the length. The returned
            // value can be a user object with no writable length property.
            Ok(output.get(vm))
        })
    }
}
