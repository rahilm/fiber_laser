//! `ProductionService`: planned-quantity start guard preventing over-production
//! beyond the work order's configured quantity.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StartGuardError {
    #[error("planned quantity reached ({completed}/{planned}) for order '{order_id}'")]
    PlannedQuantityReached {
        order_id: String,
        completed: u32,
        planned: u32,
    },
    #[error("production order not found: {0}")]
    NotFound(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionOrder {
    pub id: String,
    pub name: String,
    pub planned_qty: u32,
    pub completed_qty: u32,
    pub allow_overrun: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ProductionService {
    orders: Vec<ProductionOrder>,
}

impl ProductionService {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn orders(&self) -> &[ProductionOrder] {
        &self.orders
    }

    pub fn register_order(&mut self, order: ProductionOrder) {
        if let Some(existing) = self.orders.iter_mut().find(|o| o.id == order.id) {
            *existing = order;
        } else {
            self.orders.push(order);
        }
    }

    pub fn can_start(&self, order_id: &str) -> Result<(), StartGuardError> {
        let order = self
            .orders
            .iter()
            .find(|o| o.id == order_id)
            .ok_or_else(|| StartGuardError::NotFound(order_id.to_string()))?;
        if !order.allow_overrun && order.completed_qty >= order.planned_qty {
            return Err(StartGuardError::PlannedQuantityReached {
                order_id: order.id.clone(),
                completed: order.completed_qty,
                planned: order.planned_qty,
            });
        }
        Ok(())
    }

    pub fn record_completion(&mut self, order_id: &str, qty: u32) -> Result<u32, StartGuardError> {
        let order = self
            .orders
            .iter_mut()
            .find(|o| o.id == order_id)
            .ok_or_else(|| StartGuardError::NotFound(order_id.to_string()))?;
        order.completed_qty = order.completed_qty.saturating_add(qty);
        Ok(order.completed_qty)
    }
}
