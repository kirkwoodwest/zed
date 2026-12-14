use anyhow::{Context, Result};
use gpui_wgpu::{ExternalWgpuContext, wgpu};
use windows::{
    Win32::Graphics::{
        Direct3D::{D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1},
        Direct3D11::{D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_DEBUG, ID3D11Device},
        Direct3D11on12::{D3D11On12CreateDevice, ID3D11On12Device},
        Direct3D12::{ID3D12CommandQueue, ID3D12Device},
        Dxgi::IDXGIAdapter1,
    },
    core::{IUnknown, Interface},
};

use super::{DirectXDevices, check_debug_layer_available, get_dxgi_factory};

#[derive(Clone)]
pub(crate) struct SharedDx12 {
    pub(crate) on12: ID3D11On12Device,
    pub(crate) device: ID3D12Device,
    pub(crate) queue: ID3D12CommandQueue,
    pub(crate) wgpu: ExternalWgpuContext,
}

pub(super) fn create_devices() -> Result<DirectXDevices> {
    let debug_layer = check_debug_layer_available();
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle().with_env();
    descriptor.backends = wgpu::Backends::DX12;
    // The viewport shaders use loops that FXC cannot compile.
    descriptor.backend_options.dx12.shader_compiler = wgpu::Dx12Compiler::default_dynamic_dxc();
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        ..Default::default()
    }))
    .context("Requesting a DX12 adapter for GPUI (requires dxcompiler.dll on PATH)")?;
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("GPUI shared DX12 device"),
            required_limits: wgpu::Limits::downlevel_defaults()
                .using_resolution(adapter.limits())
                .using_alignment(adapter.limits()),
            ..Default::default()
        }),
    )
    .context("Creating the GPUI wgpu DX12 device")?;
    let (d3d12_device, d3d12_queue) = {
        let hal = unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }
            .context("GPUI wgpu device is not backed by DX12")?;
        (hal.raw_device().clone(), hal.raw_queue().clone())
    };

    let dxgi_factory = get_dxgi_factory(debug_layer).context("Creating DXGI factory")?;
    let luid = unsafe { d3d12_device.GetAdapterLuid() };
    let dxgi_adapter: IDXGIAdapter1 = unsafe { dxgi_factory.EnumAdapterByLuid(luid) }
        .context("Resolving the wgpu DXGI adapter by LUID")?;
    let mut flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
    if debug_layer {
        flags |= D3D11_CREATE_DEVICE_DEBUG;
    }
    let command_queue: IUnknown = d3d12_queue.cast()?;
    let mut device11: Option<ID3D11Device> = None;
    let mut context11 = None;
    unsafe {
        D3D11On12CreateDevice(
            &d3d12_device,
            flags.0 as u32,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            Some(&[Some(command_queue)]),
            0,
            Some(&mut device11),
            Some(&mut context11),
            None,
        )
    }
    .context("Creating the GPUI D3D11On12 device")?;
    let device11 = device11.context("Missing D3D11On12 device")?;
    let on12 = device11.cast().context("Querying ID3D11On12Device")?;
    log::info!(
        "GPUI D3D11On12 and wgpu share a DX12 device and queue on {}",
        adapter.get_info().name
    );
    Ok(DirectXDevices {
        adapter: dxgi_adapter,
        dxgi_factory,
        device: device11,
        device_context: context11.context("Missing D3D11On12 context")?,
        external: SharedDx12 {
            on12,
            device: d3d12_device,
            queue: d3d12_queue,
            wgpu: ExternalWgpuContext::new(device, queue),
        },
    })
}
