use crate::error::AppError;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSFilePromiseReceiver, NSPasteboard, NSPasteboardItem};
use objc2_foundation::{NSArray, NSData, NSString};

type ItemData = Vec<(String, Vec<u8>)>;

/// One entry per original item, with the bytes of every advertised representation.
pub(crate) struct AutomaticClipboardSnapshot(Vec<ItemData>);

impl AutomaticClipboardSnapshot {
    pub(crate) fn capture() -> Option<Self> {
        let board = NSPasteboard::generalPasteboard();
        let Some(items) = board.pasteboardItems() else {
            return board
                .types()
                .filter(|types| types.is_empty())
                .map(|_| Self(Vec::new()));
        };
        Self::from_items(&items)
    }

    fn from_items(items: &NSArray<NSPasteboardItem>) -> Option<Self> {
        let promises = NSFilePromiseReceiver::readableDraggedTypes();
        let mut backup = Vec::with_capacity(items.len());
        for item in items.iter() {
            let types = item.types();
            // A file promise still needs its original provider to create the file.
            if types.is_empty() || types.iter().any(|ty| promises.containsObject(&ty)) {
                return None;
            }
            let mut representations = Vec::with_capacity(types.len());
            for ty in types.iter() {
                representations.push((ty.to_string(), item.dataForType(&ty)?.to_vec()));
            }
            backup.push(representations);
        }
        Some(Self(backup))
    }

    fn into_items(self) -> Result<Vec<Retained<NSPasteboardItem>>, AppError> {
        let mut items = Vec::with_capacity(self.0.len());
        for representations in self.0 {
            let item = NSPasteboardItem::new();
            for (ty, data) in representations {
                if !item.setData_forType(&NSData::with_bytes(&data), &NSString::from_str(&ty)) {
                    return Err("Cannot prepare pasteboard representation".into());
                }
            }
            items.push(item);
        }
        Ok(items)
    }

    pub(crate) fn restore(self, revision: u64) -> Result<(), AppError> {
        let items: Vec<_> = self
            .into_items()?
            .into_iter()
            .map(ProtocolObject::from_retained)
            .collect();
        let items = NSArray::from_retained_slice(&items);
        let board = NSPasteboard::generalPasteboard();
        // Preparing a large item can take time. Recheck immediately before clearing.
        if board.changeCount() as u64 == revision {
            let cleared = board.clearContents();
            if !items.is_empty() && board.changeCount() == cleared && !board.writeObjects(&items) {
                return Err("Cannot restore pasteboard items".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_preserves_item_boundaries_private_types_and_raw_bytes() {
        let expected = vec![
            vec![
                ("public.utf8-plain-text".into(), b"old text".to_vec()),
                ("org.textgo.test.private".into(), vec![0, 251, 7]),
            ],
            vec![("org.textgo.test.private".into(), vec![19, 17])],
        ];
        let items = AutomaticClipboardSnapshot(expected.clone())
            .into_items()
            .unwrap();
        let backup =
            AutomaticClipboardSnapshot::from_items(&NSArray::from_retained_slice(&items)).unwrap();
        let reconstructed = backup.into_items().unwrap();
        assert_eq!(reconstructed.len(), expected.len());
        for (item, expected) in reconstructed.iter().zip(expected) {
            assert_eq!(item.types().len(), expected.len());
            for (ty, bytes) in expected {
                assert_eq!(
                    item.dataForType(&NSString::from_str(&ty)).unwrap().to_vec(),
                    bytes
                );
            }
        }
        assert!(AutomaticClipboardSnapshot::from_items(&NSArray::new())
            .unwrap()
            .0
            .is_empty());
    }

    #[test]
    fn a_file_promise_prevents_the_entire_automatic_backup() {
        let promise = NSFilePromiseReceiver::readableDraggedTypes().objectAtIndex(0);
        let item = NSPasteboardItem::new();
        assert!(item.setData_forType(&NSData::with_bytes(&[1]), &promise));
        assert!(
            AutomaticClipboardSnapshot::from_items(&NSArray::from_retained_slice(&[item]))
                .is_none()
        );
    }
}
