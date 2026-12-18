use super::*;

#[test]
fn embedded_hlsl_compiles_with_fxc() {
    let render = include_str!("../../../shaders/render.hlsl");
    let calibration = include_str!("../../../shaders/calibration.hlsl");
    compile_shader(render, "render.hlsl", "VSMain", "vs_5_0").unwrap();
    compile_shader(render, "render.hlsl", "PSRender", "ps_5_0").unwrap();
    compile_shader(calibration, "calibration.hlsl", "PSCalibration", "ps_5_0").unwrap();
}

#[test]
fn constant_buffer_layout_matches_hlsl_alignment() {
    assert_eq!(size_of::<RenderConstants>(), 112);
    assert_eq!(size_of::<CalibrationConstants>(), 176);
    assert_eq!(size_of::<RenderConstants>() % 16, 0);
    assert_eq!(size_of::<CalibrationConstants>() % 16, 0);
}

// Only synthetic test textures are read back. The production renderer binds the
// very same shaders, constants and rasterizer to its swap-chain target.
use crate::calibration::Rotation;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_SUBRESOURCE_DATA,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};

#[test]
fn shader_preserves_corner_order_and_rotates_clockwise() -> Result<()> {
    test_corner_mapping(D3D_DRIVER_TYPE_WARP)
}

#[test]
#[ignore = "requires a Direct3D 11 hardware adapter"]
fn hardware_shader_corner_order() -> Result<()> {
    test_corner_mapping(D3D_DRIVER_TYPE_HARDWARE)
}

fn test_corner_mapping(driver: D3D_DRIVER_TYPE) -> Result<()> {
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    let (device, context) = (device.unwrap(), context.unwrap());
    let pipeline = Pipeline::new(&device)?;
    const N: u32 = 512;
    let output = D3D11_TEXTURE2D_DESC {
        Width: N,
        Height: N,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
        ..Default::default()
    };
    let input = D3D11_TEXTURE2D_DESC {
        Width: 2,
        Height: 2,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        ..output
    };
    let staging = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        ..output
    };
    let (mut src, mut dst, mut readback, mut target) = (None, None, None, None);
    let (r, g, b, w) = (
        0xff0000ff_u32,
        0xff00ff00_u32,
        0xffff0000_u32,
        0xffffffff_u32,
    );
    let pixels = [r, g, b, w];
    let data = D3D11_SUBRESOURCE_DATA {
        pSysMem: pixels.as_ptr().cast(),
        SysMemPitch: 8,
        SysMemSlicePitch: 0,
    };
    unsafe {
        device.CreateTexture2D(&input, Some(&data), Some(&mut src))?;
        device.CreateTexture2D(&output, None, Some(&mut dst))?;
        device.CreateTexture2D(&staging, None, Some(&mut readback))?;
        device.CreateRenderTargetView(dst.as_ref().unwrap(), None, Some(&mut target))?;
    }
    let (dst, readback, target) = (dst.unwrap(), readback.unwrap(), target.unwrap());
    let srv = create_texture_srv(&device, &src.unwrap())?;
    let sample = |draw: Draw<'_>, points: [(usize, usize); 4]| -> Result<[u32; 4]> {
        pipeline.draw(&context, &target, draw)?;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            context.OMSetRenderTargets(None, None);
            context.CopyResource(&readback, &dst);
            context.Map(&readback, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let values = points.map(|(x, y)| {
                assert!(x < N as usize && y < N as usize);
                mapped
                    .pData
                    .cast::<u8>()
                    .add(y * mapped.RowPitch as usize + x * 4)
                    .cast::<u32>()
                    .read_unaligned()
            });
            context.Unmap(&readback, 0);
            Ok(values)
        }
    };
    // Row-major order TL, TR, BL, BR. Probe texel centres, allowing for
    // sub-pixel differences in the sharpening kernels.
    for (rotation, expected) in
        Rotation::ALL
            .into_iter()
            .zip([[r, g, b, w], [b, r, w, g], [w, b, g, r], [g, w, r, b]])
    {
        let cal = Calibration {
            rotation,
            ..Default::default()
        };
        let plan = cal.render_plan(N, N, 1.0, false)?;
        for filter in SamplingFilter::ALL {
            let constants = RenderConstants::new(&plan, (2, 2), filter, false, false, 80.);
            let corners = sample(
                Draw::Capture(&constants, &srv),
                [(127, 127), (384, 127), (127, 384), (384, 384)],
            )?;
            let dominant = corners
                .map(|v| {
                    v.to_le_bytes()
                        .map(|channel| if channel > 128 { 255 } else { 0 })
                })
                .map(u32::from_le_bytes);
            assert_eq!(dominant, expected, "{rotation} {filter:?}: {corners:08x?}");
        }
        // The left stem of 上 in the top cell rotates with the source.
        let constants = CalibrationConstants::new(&cal, None, (N, N), false, 80.);
        let stems = sample(
            Draw::Calibration(&constants),
            [(209, 32), (479, 209), (302, 479), (32, 302)],
        )?;
        for (i, pixel) in stems.into_iter().enumerate() {
            let [red, green, blue, _] = pixel.to_le_bytes();
            assert_eq!(
                red > 220 && green > 110 && blue < 60,
                i as u32 == rotation.quarter_turns(),
                "{rotation} marker {i}: {pixel:08x}"
            );
        }
    }
    // A non-affine trapezoid exercises the entire projective denominator.
    let cal = Calibration {
        perspective_enabled: true,
        quad: [[0.2, 0.1], [0.8, 0.1], [0.95, 0.9], [0.05, 0.9]],
        ..Default::default()
    };
    let plan = cal.render_plan(N, N, 1., false)?;
    let constants =
        RenderConstants::new(&plan, (2, 2), SamplingFilter::Bilinear, false, false, 80.);
    let corners = sample(
        Draw::Capture(&constants, &srv),
        [(111, 61), (400, 61), (48, 442), (462, 442)],
    )?;
    assert_eq!(corners, [r, g, b, w]);
    // A top-only margin must leave the top edge dark on both paths.
    let cal = Calibration {
        top: 0.25,
        ..Default::default()
    };
    let constants = CalibrationConstants::new(&cal, None, (N, N), false, 80.);
    let [top, edge, _, _] = sample(
        Draw::Calibration(&constants),
        [(160, 48), (160, 128), (160, 384), (160, 456)],
    )?;
    assert!(
        top & 255 < 12 && edge & 255 > 240,
        "top={top:08x}, edge={edge:08x}"
    );
    let plan = cal.render_plan(N, N, 1., true)?;
    let constants =
        RenderConstants::new(&plan, (2, 2), SamplingFilter::Bilinear, false, false, 80.);
    let corners = sample(
        Draw::Capture(&constants, &srv),
        [(32, 40), (480, 40), (32, 456), (480, 456)],
    )?;
    assert_eq!(corners, [0xff000000, 0xff000000, b, w]);
    Ok(())
}
