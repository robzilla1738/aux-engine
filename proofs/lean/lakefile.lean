import Lake
open Lake DSL

package «AuxProofs» where
  leanOptions := #[
    ⟨`autoImplicit, false⟩
  ]

lean_lib «AuxProofs» where
  srcDir := "."

@[default_target]
lean_exe «aux-proofs» where
  root := `Main
