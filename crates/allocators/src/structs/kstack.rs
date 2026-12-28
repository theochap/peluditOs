use crate::{
    kbox::KBox,
    kmalloc::{Error, KMalloc},
};

struct KStackInner<T: 'static> {
    head: T,
    tail: KStack<T>,
}

pub struct KStack<T: 'static>(Option<KBox<KStackInner<T>>>);

impl<T: 'static> Default for KStack<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<T: 'static> KStack<T> {
    pub fn new(kbox_maker: &mut KMalloc, head: T) -> Result<Self, Error> {
        let list = KMalloc::new_box(
            kbox_maker,
            KStackInner {
                head,
                tail: Self(None),
            },
        )?;
        Ok(Self(Some(list)))
    }

    pub fn new_with_tail(kbox_maker: &mut KMalloc, head: T, tail: Self) -> Result<Self, Error> {
        let list = KMalloc::new_box(kbox_maker, KStackInner { head, tail })?;
        Ok(Self(Some(list)))
    }

    pub fn push(&mut self, kbox_maker: &mut KMalloc, value: T) -> Result<(), Error> {
        // Allocate the new node before touching the stack, so that it stays intact if we run out of memory.
        let mut node = kbox_maker.new_box(KStackInner {
            head: value,
            tail: Self(None),
        })?;
        node.tail = Self(self.0.take());
        self.0 = Some(node);
        Ok(())
    }

    pub fn head(&self) -> Option<&T> {
        self.0.as_ref().map(|inner| &inner.head)
    }

    pub fn head_mut(&mut self) -> Option<&mut T> {
        self.0.as_mut().map(|inner| &mut inner.head)
    }

    pub fn tail(&self) -> Option<&Self> {
        self.0.as_ref().map(|inner| &inner.tail)
    }

    pub fn tail_mut(&mut self) -> Option<&mut Self> {
        self.0.as_mut().map(|inner| &mut inner.tail)
    }

    pub fn pop(&mut self, kbox_maker: &mut KMalloc) -> Option<T> {
        let KStackInner { head, tail } = kbox_maker.free_box(self.0.take()?);
        *self = tail;
        Some(head)
    }

    pub fn apply<F: Fn(&mut T)>(&mut self, f: F) {
        let mut next = Some(self);

        while let Some(next_list) = next
            && let Some(head) = next_list.head_mut()
        {
            f(head);
            next = next_list.tail_mut();
        }
    }

    pub fn apply_until<Out, Err, F: FnMut(&mut T) -> Result<Option<Out>, Err>>(
        &mut self,
        mut f: F,
    ) -> Result<Option<Out>, Err> {
        let mut next = Some(self);

        while let Some(next_list) = next
            && let Some(head) = next_list.head_mut()
        {
            match f(head) {
                Err(err) => return Err(err),
                Ok(Some(out)) => return Ok(Some(out)),
                Ok(None) => next = next_list.tail_mut(),
            }
        }

        Ok(None)
    }

    pub fn iter(&'_ self) -> KListIter<'_, T> {
        KListIter(Some(self))
    }
}

pub struct KListIter<'a, T: 'static>(Option<&'a KStack<T>>);

impl<'a, T: 'static> Iterator for KListIter<'a, T> {
    type Item = &'a T;

    fn next(&mut self) -> Option<Self::Item> {
        let list = self.0?;
        let head = list.head()?;
        self.0 = list.tail();
        Some(head)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_kstack_pop_until_empty() {
        let mut mem = vec![0_u8; 4096];
        let start = mem.as_mut_ptr() as usize;
        let mut kmalloc = KMalloc::new(start, start + 4096);

        let mut stack = KStack::new(&mut kmalloc, 1).unwrap();
        stack.push(&mut kmalloc, 2).unwrap();

        assert_eq!(stack.pop(&mut kmalloc), Some(2));
        assert_eq!(stack.pop(&mut kmalloc), Some(1));
        assert_eq!(stack.pop(&mut kmalloc), None);
        assert_eq!(stack.head(), None);

        // The memory of the elements that were removed is used again.
        let offset = kmalloc.offset;
        stack.push(&mut kmalloc, 3).unwrap();
        assert_eq!(kmalloc.offset, offset);
        assert_eq!(stack.pop(&mut kmalloc), Some(3));
    }

    /// Running out of memory shouldn't lose the elements that are already in the stack.
    #[test]
    fn test_kstack_failed_push_keeps_elements() {
        let mut mem = vec![0_u8; 128];
        let start = mem.as_mut_ptr() as usize;
        let mut kmalloc = KMalloc::new(start, start + 128);

        let mut stack = KStack::new(&mut kmalloc, 0).unwrap();
        let mut len = 1;
        while stack.push(&mut kmalloc, len).is_ok() {
            len += 1;
        }

        assert!(stack.iter().copied().eq((0..len).rev()));
    }
}
