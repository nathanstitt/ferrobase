import type { ViewProps } from '../../../../Libraries/Components/View/ViewPropTypes';
import type { DirectEventHandler, Double, Int32 } from '../../../../Libraries/Types/CodegenTypes';
import type { HostComponent } from '../../types/HostComponent';
import codegenNativeComponent from '../../../../Libraries/Utilities/codegenNativeComponent';
export type NativeModeChangeEvent = Readonly<{
  mode: Int32,
  targetRect: Readonly<{
    x: Double,
    y: Double,
    width: Double,
    height: Double,
  }>,
  thresholdRect: Readonly<{
    x: Double,
    y: Double,
    width: Double,
    height: Double,
  }>,
}>;
type VirtualViewExperimentalNativeProps = Readonly<{
  ...ViewProps,
  initialHidden?: boolean,
  removeClippedSubviews?: boolean,
  renderState: Int32,
  onModeChange?: ?DirectEventHandler<NativeModeChangeEvent>,
}>;
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'VirtualViewExperimental';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "VirtualViewExperimental",
  directEventTypes: {
    topModeChange: {
      registrationName: "onModeChange"
    }
  },
  validAttributes: {
    initialHidden: true,
    removeClippedSubviews: true,
    renderState: true,
    ...ConditionallyIgnoredEventHandlers({
      onModeChange: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
