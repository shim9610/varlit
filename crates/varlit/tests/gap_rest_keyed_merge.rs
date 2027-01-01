//! `merge_keyed_files::<T>` over inputs that also hold deletes and op
//! records of another keyed block with the same key type: those belong to
//! the other block and must not touch `T`'s keys.

use varlit::{VarlitBlock, VarlitEmpty, VarlitFile, VarlitMerge, merge_keyed_files, varlit_format};

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 1, version = 1, kind = "variable", key = "id")]
struct Account {
    #[varlit(field_id = 1)]
    id: u32,
    #[varlit(field_id = 2)]
    name: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 2, version = 1, kind = "variable")]
struct AccountOp {
    #[varlit(field_id = 1)]
    name: String,
}

impl VarlitMerge for Account {
    type Op = AccountOp;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.name = op.name;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 3, version = 1, kind = "variable", key = "id")]
struct Device {
    #[varlit(field_id = 1)]
    id: u32,
    #[varlit(field_id = 2)]
    label: String,
}

#[derive(Clone, Debug, PartialEq, VarlitBlock)]
#[varlit(id = 4, version = 1, kind = "variable")]
struct DeviceOp {
    #[varlit(field_id = 1)]
    label: String,
}

impl VarlitMerge for Device {
    type Op = DeviceOp;

    fn apply_op(&mut self, op: Self::Op) -> varlit::Result<()> {
        self.label = op.label;
        Ok(())
    }
}

varlit_format! {
    struct TwoKeyed {
        magic: b"MERGEGAP";
        version: 1;
        endian: little;
        blocks: [Account, AccountOp, Device, DeviceOp];
    }
}

fn account(id: u32, name: &str) -> Account {
    Account {
        id,
        name: name.into(),
    }
}

fn device(id: u32, label: &str) -> Device {
    Device {
        id,
        label: label.into(),
    }
}

fn get<T>(file: &VarlitFile, id: u32) -> varlit::Result<Option<T>>
where
    T: varlit::VarlitKeyedBlock<Key = u32> + VarlitEmpty,
{
    let mut out = T::empty();
    Ok(file.keyed_blocks::<T>()?.get(&id, &mut out)?.then_some(out))
}

#[test]
fn deletes_and_ops_of_another_keyed_block_leave_the_merged_block_alone() -> varlit::Result<()> {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base.vl");
    let delta = dir.path().join("delta.vl");
    {
        let mut file = VarlitFile::create(TwoKeyed::spec(), &base)?;
        for id in 1..=3 {
            file.push(&account(id, "account"))?;
            file.push(&device(id, "device"))?;
        }
        file.sync()?;
    }
    {
        // Every key the delta touches exists in both blocks.
        let mut file = VarlitFile::create(TwoKeyed::spec(), &delta)?;
        file.delete::<Device>(&1)?;
        file.push_op::<Device>(
            &2,
            &DeviceOp {
                label: "relabelled".into(),
            },
        )?;
        file.push_op::<Account>(
            &3,
            &AccountOp {
                name: "renamed".into(),
            },
        )?;
        file.sync()?;
    }

    let accounts = dir.path().join("accounts.vl");
    merge_keyed_files::<Account, _>(TwoKeyed::spec(), &base, &[&delta], &accounts)?;
    let merged = VarlitFile::open_readonly(TwoKeyed::spec(), &accounts)?;
    assert_eq!(merged.keyed_blocks::<Account>()?.len(), 3);
    // The device's delete and op named keys 1 and 2: both accounts stand.
    assert_eq!(get(&merged, 1)?, Some(account(1, "account")));
    assert_eq!(get(&merged, 2)?, Some(account(2, "account")));
    assert_eq!(get(&merged, 3)?, Some(account(3, "renamed")));

    let devices = dir.path().join("devices.vl");
    merge_keyed_files::<Device, _>(TwoKeyed::spec(), &base, &[&delta], &devices)?;
    let merged = VarlitFile::open_readonly(TwoKeyed::spec(), &devices)?;
    assert_eq!(merged.keyed_blocks::<Device>()?.len(), 2);
    assert_eq!(get::<Device>(&merged, 1)?, None);
    assert_eq!(get(&merged, 2)?, Some(device(2, "relabelled")));
    // The account's op named key 3: the device there is untouched.
    assert_eq!(get(&merged, 3)?, Some(device(3, "device")));
    Ok(())
}
