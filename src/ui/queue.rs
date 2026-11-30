use super::menu::MenuItem;

/// Editable execution plan shown before anything runs.
#[derive(Debug, Clone, Default)]
pub struct ActionQueue {
    pub items: Vec<MenuItem>,
    pub cursor: usize,
}

impl ActionQueue {
    pub fn new(items: Vec<MenuItem>) -> Self {
        Self { items, cursor: 0 }
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    pub fn down(&mut self) {
        if self.cursor + 1 < self.items.len() {
            self.cursor += 1;
        }
    }
    pub fn up(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }
    pub fn remove_current(&mut self) {
        if self.cursor < self.items.len() {
            self.items.remove(self.cursor);
            if self.cursor >= self.items.len() {
                self.cursor = self.items.len().saturating_sub(1);
            }
        }
    }
    pub fn move_up(&mut self) {
        if self.cursor > 0 {
            self.items.swap(self.cursor, self.cursor - 1);
            self.cursor -= 1;
        }
    }
    pub fn move_down(&mut self) {
        if self.cursor + 1 < self.items.len() {
            self.items.swap(self.cursor, self.cursor + 1);
            self.cursor += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_queue() {
        let mut q = ActionQueue::new(vec![MenuItem::Update, MenuItem::Install, MenuItem::Remove]);
        q.move_down();
        assert_eq!(q.items, vec![MenuItem::Install, MenuItem::Update, MenuItem::Remove]);
        assert_eq!(q.cursor, 1);
        q.move_up();
        assert_eq!(q.items[0], MenuItem::Update);
        q.cursor = 2;
        q.remove_current();
        assert_eq!(q.items.len(), 2);
        assert_eq!(q.cursor, 1);
    }
}
