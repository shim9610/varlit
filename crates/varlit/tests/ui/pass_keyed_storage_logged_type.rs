use varlit::varlit_format;

// Keyed storage keeps a root for at most 64 keyed block types. A keyed block
// type placed in the log takes none: 65 keyed types, one of them in the log.
varlit_format! {
    pub format ManyKeyedOneLogged {
        magic: b"MANYLOGS";
        version: 1;
        keyed_storage: in_place;
        blocks {
            variable Item1(id = 1, key = [id]) { id: u64 }
            variable Item2(id = 2, key = [id]) { id: u64 }
            variable Item3(id = 3, key = [id]) { id: u64 }
            variable Item4(id = 4, key = [id]) { id: u64 }
            variable Item5(id = 5, key = [id]) { id: u64 }
            variable Item6(id = 6, key = [id]) { id: u64 }
            variable Item7(id = 7, key = [id]) { id: u64 }
            variable Item8(id = 8, key = [id]) { id: u64 }
            variable Item9(id = 9, key = [id]) { id: u64 }
            variable Item10(id = 10, key = [id]) { id: u64 }
            variable Item11(id = 11, key = [id]) { id: u64 }
            variable Item12(id = 12, key = [id]) { id: u64 }
            variable Item13(id = 13, key = [id]) { id: u64 }
            variable Item14(id = 14, key = [id]) { id: u64 }
            variable Item15(id = 15, key = [id]) { id: u64 }
            variable Item16(id = 16, key = [id]) { id: u64 }
            variable Item17(id = 17, key = [id]) { id: u64 }
            variable Item18(id = 18, key = [id]) { id: u64 }
            variable Item19(id = 19, key = [id]) { id: u64 }
            variable Item20(id = 20, key = [id]) { id: u64 }
            variable Item21(id = 21, key = [id]) { id: u64 }
            variable Item22(id = 22, key = [id]) { id: u64 }
            variable Item23(id = 23, key = [id]) { id: u64 }
            variable Item24(id = 24, key = [id]) { id: u64 }
            variable Item25(id = 25, key = [id]) { id: u64 }
            variable Item26(id = 26, key = [id]) { id: u64 }
            variable Item27(id = 27, key = [id]) { id: u64 }
            variable Item28(id = 28, key = [id]) { id: u64 }
            variable Item29(id = 29, key = [id]) { id: u64 }
            variable Item30(id = 30, key = [id]) { id: u64 }
            variable Item31(id = 31, key = [id]) { id: u64 }
            variable Item32(id = 32, key = [id]) { id: u64 }
            variable Item33(id = 33, key = [id]) { id: u64 }
            variable Item34(id = 34, key = [id]) { id: u64 }
            variable Item35(id = 35, key = [id]) { id: u64 }
            variable Item36(id = 36, key = [id]) { id: u64 }
            variable Item37(id = 37, key = [id]) { id: u64 }
            variable Item38(id = 38, key = [id]) { id: u64 }
            variable Item39(id = 39, key = [id]) { id: u64 }
            variable Item40(id = 40, key = [id]) { id: u64 }
            variable Item41(id = 41, key = [id]) { id: u64 }
            variable Item42(id = 42, key = [id]) { id: u64 }
            variable Item43(id = 43, key = [id]) { id: u64 }
            variable Item44(id = 44, key = [id]) { id: u64 }
            variable Item45(id = 45, key = [id]) { id: u64 }
            variable Item46(id = 46, key = [id]) { id: u64 }
            variable Item47(id = 47, key = [id]) { id: u64 }
            variable Item48(id = 48, key = [id]) { id: u64 }
            variable Item49(id = 49, key = [id]) { id: u64 }
            variable Item50(id = 50, key = [id]) { id: u64 }
            variable Item51(id = 51, key = [id]) { id: u64 }
            variable Item52(id = 52, key = [id]) { id: u64 }
            variable Item53(id = 53, key = [id]) { id: u64 }
            variable Item54(id = 54, key = [id]) { id: u64 }
            variable Item55(id = 55, key = [id]) { id: u64 }
            variable Item56(id = 56, key = [id]) { id: u64 }
            variable Item57(id = 57, key = [id]) { id: u64 }
            variable Item58(id = 58, key = [id]) { id: u64 }
            variable Item59(id = 59, key = [id]) { id: u64 }
            variable Item60(id = 60, key = [id]) { id: u64 }
            variable Item61(id = 61, key = [id]) { id: u64 }
            variable Item62(id = 62, key = [id]) { id: u64 }
            variable Item63(id = 63, key = [id]) { id: u64 }
            variable Item64(id = 64, key = [id]) { id: u64 }
            variable Item65(id = 65, key = [id], keyed_storage = log) { id: u64 }
        }
    }
}

fn main() {
    ManyKeyedOneLogged::spec()
        .validate()
        .expect("64 block types in keyed storage");
}
