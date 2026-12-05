use crate::error::AppError;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_app_kit::{
    NSFilePromiseReceiver, NSPasteboard, NSPasteboardItem, NSPasteboardTypeString,
    NSPasteboardWriting,
};
use objc2_foundation::{NSArray, NSData, NSString};

type ItemData = Vec<(String, Vec<u8>)>;

/// One entry per original item, with the bytes of every advertised representation.
pub(crate) struct ClipboardSnapshot(Vec<ItemData>);

impl ClipboardSnapshot {
    pub(crate) fn capture() -> Option<Self> {
        Self::capture_items(true)
    }

    pub(crate) fn capture_available() -> Result<Self, AppError> {
        Self::capture_items(false).ok_or_else(|| "Cannot read pasteboard items".into())
    }

    fn capture_items(require_all: bool) -> Option<Self> {
        let board = NSPasteboard::generalPasteboard();
        let Some(items) = board.pasteboardItems() else {
            return board
                .types()
                .filter(|types| types.is_empty())
                .map(|_| Self(Vec::new()));
        };
        Self::from_items(&items, require_all)
    }

    fn from_items(items: &NSArray<NSPasteboardItem>, require_all: bool) -> Option<Self> {
        let promises = NSFilePromiseReceiver::readableDraggedTypes();
        let mut backup = Vec::with_capacity(items.len());
        for item in items.iter() {
            let types = item.types();
            // A file promise still needs its original provider to create the file.
            let promised = types.iter().any(|ty| promises.containsObject(&ty));
            if require_all && (types.is_empty() || promised) {
                return None;
            }
            let mut representations = Vec::with_capacity(types.len());
            for ty in types.iter() {
                // A file promise cannot be replayed. Ordinary fallback can still
                // save the text, image and file representations alongside it.
                if promised
                    && !matches!(
                        ty.to_string().as_str(),
                        "public.utf8-plain-text"
                            | "public.rtf"
                            | "public.html"
                            | "public.png"
                            | "public.tiff"
                            | "public.file-url"
                    )
                {
                    continue;
                }
                if let Some(data) = item.dataForType(&ty) {
                    representations.push((ty.to_string(), data.to_vec()));
                } else if require_all {
                    return None;
                }
            }
            if !representations.is_empty() {
                backup.push(representations);
            }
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

    pub(crate) fn restore_if(
        self,
        allowed: impl FnOnce() -> bool,
    ) -> Result<Option<u64>, AppError> {
        let items: Vec<_> = self
            .into_items()?
            .into_iter()
            .map(ProtocolObject::from_retained)
            .collect();
        write_items(&NSArray::from_retained_slice(&items), allowed)
    }
}

pub(crate) fn write_clipboard_text_if(
    text: &str,
    allowed: impl FnOnce() -> bool,
) -> Result<Option<u64>, AppError> {
    let item = NSPasteboardItem::new();
    if !item.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString }) {
        return Err("Cannot prepare pasteboard text".into());
    }
    write_items(
        &NSArray::from_retained_slice(&[ProtocolObject::from_retained(item)]),
        allowed,
    )
}

fn write_items(
    items: &NSArray<ProtocolObject<dyn NSPasteboardWriting>>,
    allowed: impl FnOnce() -> bool,
) -> Result<Option<u64>, AppError> {
    let board = NSPasteboard::generalPasteboard();
    // Preparing a large item can take time. Check immediately before taking ownership.
    if !allowed() {
        return Ok(None);
    }
    let owned = board.clearContents();
    if board.changeCount() != owned {
        return Ok(None);
    }
    if !items.is_empty() && !board.writeObjects(items) {
        return Err("Cannot write pasteboard items".into());
    }
    // A later changeCount could already identify another application's write.
    Ok(Some(owned as u64))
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
        let items = NSArray::from_retained_slice(
            &ClipboardSnapshot(expected.clone()).into_items().unwrap(),
        );
        assert_eq!(
            ClipboardSnapshot::from_items(&items, false).unwrap().0,
            expected
        );
        let backup = ClipboardSnapshot::from_items(&items, true).unwrap();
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
        assert!(ClipboardSnapshot::from_items(&NSArray::new(), true)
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
            item.setString_forType(&NSString::from_str("caption"), unsafe {
                NSPasteboardTypeString
            })
        );
        let items = NSArray::from_retained_slice(&[item]);
        assert!(ClipboardSnapshot::from_items(&items, true).is_none());
        let available = ClipboardSnapshot::from_items(&items, false)
            .unwrap()
            .into_items()
            .unwrap();
        assert_eq!(available[0].types().len(), 1);
        assert_eq!(
            available[0]
                .stringForType(unsafe { NSPasteboardTypeString })
                .unwrap()
                .to_string(),
            "caption"
        );
    }
}
