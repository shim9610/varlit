// Looking keys up and visiting them in order.

// Included by `tree.rs`, whose module it shares.

impl Reader {
    pub(super) fn get(
        &self,
        mut root: Root,
        key: &[u8],
    ) -> ScratchResult<Option<[u8; LATEST_LEN]>> {
        if root.offset == 0 {
            if root.count != 0 {
                return Err(corrupt("invalid empty index"));
            }
            return Ok(None);
        }
        enum Step {
            Done(Option<[u8; LATEST_LEN]>),
            Child(Root, u8, Key),
        }
        let step = |node: &Node, position: Result<usize, usize>| {
            if node.height == 0 {
                return Step::Done(position.ok().map(|i| node.entries[i].value));
            }
            let at = match position {
                Ok(i) => i,
                Err(0) => return Step::Done(None),
                Err(i) => i - 1,
            };
            Step::Child(
                node.entries[at].child(),
                node.height - 1,
                node.entries[at].key.clone(),
            )
        };
        let mut expected_height = None;
        let mut minimum: Option<Key> = None;
        loop {
            let validate = |node: &Node| -> ScratchResult<()> {
                if node.birth != root.birth {
                    return Err(reclaimed_page());
                }
                if node.count != root.count {
                    return Err(corrupt("index subtree count mismatch"));
                }
                if !height_matches(expected_height, node.height) {
                    return Err(corrupt("index height mismatch"));
                }
                if minimum.as_ref().is_some_and(|k| *k != node.entries[0].key) {
                    return Err(corrupt("index separator mismatch"));
                }
                Ok(())
            };
            // Warm point reads borrow the resident value once. They neither
            // move cache entries nor increment reference counts. A cold long
            // key releases this borrow before the fallible cache fill below.
            let (cached, resident) = {
                let cache = self.cache.borrow();
                match cache.pages.get(&root.offset) {
                    Some(Some(node)) => {
                        validate(node)?;
                        (
                            Self::cached_search(&cache, node, key)?
                                .map(|position| step(node, position)),
                            true,
                        )
                    }
                    Some(None) => (None, true),
                    None => (None, false),
                }
            };
            let next = match cached {
                Some(step) => step,
                None if !resident => {
                    let node = self.read_node(root)?;
                    validate(&node)?;
                    let next = step(&node, self.search(&node, key)?);
                    self.store(root.offset, node)?;
                    next
                }
                None => {
                    let node = self.node(root)?;
                    validate(&node)?;
                    step(&node, self.search(&node, key)?)
                }
            };
            match next {
                Step::Done(value) => return Ok(value),
                Step::Child(child, height, key) => {
                    root = child;
                    expected_height = Some(height);
                    minimum = Some(key);
                }
            }
        }
    }
    pub(super) fn visit(
        &self,
        root: Root,
        visitor: &mut impl FnMut(Vec<u8>, [u8; LATEST_LEN]) -> ScratchResult<()>,
    ) -> ScratchResult<()> {
        if root.offset == 0 {
            if root.count != 0 {
                return Err(corrupt("invalid empty index"));
            }
            return Ok(());
        }
        // Nodes occupy disjoint PAGE-byte extents in a valid snapshot. Include
        // historical pages and key extents: this conservative ceiling cannot
        // reject a valid tree, even with unaligned append offsets or old roots.
        self.visit_at(
            root,
            None,
            None,
            None,
            &mut (self.end / PAGE as u64),
            visitor,
        )
    }
    fn before(
        &self,
        left: &Key,
        left_packed: &[u8],
        right: &Key,
        right_packed: &[u8],
    ) -> ScratchResult<bool> {
        let order = left.prefix[..left.len.min(16)].cmp(&right.prefix[..right.len.min(16)]);
        if !order.is_eq() || left.len <= 16 || right.len <= 16 {
            return Ok(order.then(left.len.cmp(&right.len)).is_lt());
        }
        if let Some(bytes) = right.cached(right_packed) {
            Ok(self.compare(left, bytes, left_packed)?.is_lt())
        } else {
            Ok(self
                .compare(left, &self.long_key(right)?, left_packed)?
                .is_lt())
        }
    }
    fn visit_at(
        &self,
        root: Root,
        height: Option<u8>,
        minimum: Option<&Key>,
        upper: Option<(&Key, &[u8])>,
        remaining: &mut u64,
        visitor: &mut impl FnMut(Vec<u8>, [u8; LATEST_LEN]) -> ScratchResult<()>,
    ) -> ScratchResult<()> {
        take_visit(remaining)
            .ok_or_else(|| corrupt("index traversal exceeds checkpoint extent"))?;
        let node = self.node(root)?;
        if minimum.is_some_and(|key| *key != node.entries[0].key) {
            return Err(corrupt("index separator mismatch"));
        }
        if !height_matches(height, node.height) {
            return Err(corrupt("index height mismatch"));
        }
        if let Some((bound, packed)) = upper
            && !self.before(
                &node.entries.last().unwrap().key,
                &node.key_bytes,
                bound,
                packed,
            )?
        {
            return Err(corrupt("index child exceeds separator range"));
        }
        for (i, entry) in node.entries.iter().enumerate() {
            if node.height == 0 {
                visitor(self.key(&entry.key, &node.key_bytes)?, entry.value)?;
            } else {
                self.visit_at(
                    entry.child(),
                    Some(node.height - 1),
                    Some(&entry.key),
                    node.entries
                        .get(i + 1)
                        .map(|next| (&next.key, node.key_bytes.as_slice()))
                        .or(upper),
                    remaining,
                    visitor,
                )?;
            }
        }
        Ok(())
    }
}
