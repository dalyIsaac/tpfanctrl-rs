/* Compiled in CI against the real WDK headers. Keep in sync with src/nt.rs. */
#include <ntifs.h>

C_ASSERT(FIELD_OFFSET(DRIVER_OBJECT, DeviceObject) == 0x08);
C_ASSERT(FIELD_OFFSET(DRIVER_OBJECT, DriverUnload) == 0x68);
C_ASSERT(FIELD_OFFSET(DRIVER_OBJECT, MajorFunction) == 0x70);
C_ASSERT(sizeof(DRIVER_OBJECT) == 0x150);
C_ASSERT(FIELD_OFFSET(IRP, AssociatedIrp.SystemBuffer) == 0x18);
C_ASSERT(FIELD_OFFSET(IRP, IoStatus) == 0x30);
C_ASSERT(FIELD_OFFSET(IO_STATUS_BLOCK, Information) == 0x08);
C_ASSERT(FIELD_OFFSET(IRP, Tail.Overlay.CurrentStackLocation) == 0xB8);
C_ASSERT(FIELD_OFFSET(IO_STACK_LOCATION, Parameters) == 0x08);
C_ASSERT(FIELD_OFFSET(IO_STACK_LOCATION, Parameters.DeviceIoControl.OutputBufferLength) == 0x08);
C_ASSERT(FIELD_OFFSET(IO_STACK_LOCATION, Parameters.DeviceIoControl.InputBufferLength) == 0x10);
C_ASSERT(FIELD_OFFSET(IO_STACK_LOCATION, Parameters.DeviceIoControl.IoControlCode) == 0x18);
C_ASSERT(FIELD_OFFSET(SECURITY_SUBJECT_CONTEXT, ClientToken) == 0x00);
C_ASSERT(FIELD_OFFSET(SECURITY_SUBJECT_CONTEXT, PrimaryToken) == 0x10);
C_ASSERT(sizeof(SECURITY_SUBJECT_CONTEXT) == 0x20);
C_ASSERT(sizeof(KMUTEX) == 0x38);
C_ASSERT(sizeof(UNICODE_STRING) == 0x10);

C_ASSERT(IRP_MJ_CREATE == 0x00);
C_ASSERT(IRP_MJ_CLOSE == 0x02);
C_ASSERT(IRP_MJ_DEVICE_CONTROL == 0x0E);
C_ASSERT(IRP_MJ_CLEANUP == 0x12);
C_ASSERT(FILE_DEVICE_SECURE_OPEN == 0x100);

#define CTL(n) CTL_CODE(0x8000u, 0x800 + (n), METHOD_BUFFERED, FILE_READ_ACCESS | FILE_WRITE_ACCESS)
C_ASSERT(CTL(0) == 0x8000E000u);
C_ASSERT(CTL(3) == 0x8000E00Cu);

/* These fail to compile if a signature in nt.rs no longer matches the header. */
VOID (*check_unload)(PDRIVER_OBJECT) = (PDRIVER_UNLOAD)0;
NTSTATUS (*check_dispatch)(PDEVICE_OBJECT, PIRP) = (PDRIVER_DISPATCH)0;
BOOLEAN (*check_admin)(PACCESS_TOKEN) = SeTokenIsAdmin;
VOID (*check_stall)(ULONG) = KeStallExecutionProcessor;
NTSTATUS (*check_delay)(KPROCESSOR_MODE, BOOLEAN, PLARGE_INTEGER) = KeDelayExecutionThread;
