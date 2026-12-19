//! Read-only Vulkan memory telemetry for the adapter backing the composition.
use super::Sample;
use ash::vk;

pub(super) fn sample(adapter: &wgpu::Adapter) -> Option<Sample> {
    let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
    let mut properties = vk::PhysicalDeviceMemoryProperties2::default().push_next(&mut budget);
    // SAFETY: the HAL guard pins the adapter and its instance for the query.
    // Use only the adapter's own physical device, the core 1.1 entry point
    // and a supported output chain whose backing storage outlives the call.
    unsafe {
        let hal = adapter.as_hal::<wgpu::hal::api::Vulkan>()?;
        let caps = hal.physical_device_capabilities();
        if hal.shared_instance().instance_api_version() < vk::API_VERSION_1_1
            || caps.properties().api_version < vk::API_VERSION_1_1
            || !caps.supports_extension(ash::ext::memory_budget::NAME)
        {
            return None;
        }
        hal.shared_instance().raw_instance().get_physical_device_memory_properties2(hal.raw_physical_device(), &mut properties);
    }
    let memory = properties.memory_properties;
    local_heap(memory.memory_heaps.get(..memory.memory_heap_count as usize)?, &budget)
}

fn local_heap(heaps: &[vk::MemoryHeap], budget: &vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>) -> Option<Sample> {
    // Separate local heaps need not be interchangeable. Without knowing the
    // allocation's heap, keep the single-renderer fallback on those devices.
    let mut local = heaps.iter().enumerate().filter(|(_, heap)| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL));
    let (index, heap) = local.next()?;
    if local.next().is_some() || heap.size == 0 {
        return None;
    }
    Some(Sample { budget: budget.heap_budget[index].min(heap.size), usage: budget.heap_usage[index], dedicated: heap.size })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_unique_local_heap_can_fund_the_link_and_zero_room_is_authoritative() {
        let host = vk::MemoryHeap::default().size(8000);
        let local = vk::MemoryHeap::default().size(1000).flags(vk::MemoryHeapFlags::DEVICE_LOCAL);
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        budget.heap_budget[0] = host.size;
        assert!(local_heap(&[host], &budget).is_none());
        assert!(local_heap(&[host, local, local], &budget).is_none());
        assert_eq!(local_heap(&[host, local], &budget).unwrap().budget, 0);
        budget.heap_budget[1] = 1100;
        budget.heap_usage[1] = 350;
        let sample = local_heap(&[host, local], &budget).unwrap();
        assert_eq!((sample.budget, sample.usage), (local.size, budget.heap_usage[1]));
    }
}
