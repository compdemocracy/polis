import * as cdk from 'aws-cdk-lib';
import * as ec2 from 'aws-cdk-lib/aws-ec2';
import * as elbv2 from 'aws-cdk-lib/aws-elasticloadbalancingv2';
import * as logs from 'aws-cdk-lib/aws-logs';
import * as secretsmanager from 'aws-cdk-lib/aws-secretsmanager';
import * as iam from 'aws-cdk-lib/aws-iam';
import * as sns from 'aws-cdk-lib/aws-sns';
import * as subscriptions from 'aws-cdk-lib/aws-sns-subscriptions';
import * as efs from 'aws-cdk-lib/aws-efs';
import { Construct } from 'constructs';
import * as s3 from 'aws-cdk-lib/aws-s3';
import * as events from 'aws-cdk-lib/aws-events';
import * as targets from 'aws-cdk-lib/aws-events-targets';
import * as ssm from 'aws-cdk-lib/aws-ssm';

// custom constructs for code organization
import createPolisVPC from '../vpc';
import { createDBBackupLambda } from '../lambda/lambda';
import {
  instanceTypeWeb,
  machineImageWeb,
  instanceTypeMathWorker,
  machineImageMathWorker,
  instanceTypeDelphiSmall,
  machineImageDelphiSmall,
  instanceTypeDelphiLarge,
  machineImageDelphiLarge,
  instanceTypeOllama,
  machineImageOllama
} from '../ec2';
import createSecurityGroups from '../securityGroups';
import createRoles from '../iamRoles';
import createECRRepos from '../ecr';
import createDBResources from '../db';
import createDelphiTables from '../dynamodb';
import configureLaunchTemplates from '../launchTemplates';
import createAutoScalingAndAlarms from '../autoscaling';
import createCodedeployConfig from '../codedeploy';
import createALBAndDNS from '../dns';
import createSecretsAndDependencies from '../secrets';
import createOperationalAlarms, { alarmsEnabled, requireAlarmEmail } from '../alarms';
import createMathPollerAlarms, { mathPollerAlarmsEnabled } from '../mathPollerAlarms';
import createWorkerClasses, {
  createWorkerRoles, largeClassEnabled, mathLargeRow, workerClassesSettings,
} from '../workerClasses';
import createOpsDashboardsAccess, { opsDashboardsEnabled } from '../opsDashboards';
import { ImportWorkerService } from './import-worker-service';
import { CertificationCiEc2 } from '../ciEc2';
import { configureAlbIngress, originHeader } from '../originAccess';
import { BuildBox } from '../buildBox';
import { NarrativeBox, NARRATIVE_LOGIN_SECRET_DEFAULT, narrativeBoxEnabled } from '../narrativeBox';
import { CoordinatorInactiveService, coordinatorInactiveEnabled } from '../coordinator';

interface PolisStackProps extends cdk.StackProps {
  enableSSHAccess?: boolean; // Make optional, default to false
  enableOllama?: boolean; // Gate the Ollama GPU stack (default false)
  envFile: string;
  branch?: string;
  sshAllowedIpRange?: string; // Add a property for SSH access control
  webKeyPairName?: string;    // Key pair for web instances
  mathWorkerKeyPairName?: string; // Key pair for math worker
  delphiSmallKeyPairName?: string; // Key pair for small Delphi instances
  delphiLargeKeyPairName?: string; // Key pair for large Delphi instance
  ollamaKeyPairName?: string; // Key pair for Ollama instance - NEW
}

export class CdkStack extends cdk.Stack {
  constructor(scope: Construct, id: string, props: PolisStackProps) {
    super(scope, id, props);

    // The Ollama GPU stack is temporarily retired to cut cost. Everything it
    // needs (ASG, GPU launch template, EFS, internal NLB, service-URL secret,
    // SG rules and outputs) is gated behind this flag (CDK_ENABLE_OLLAMA). The
    // self-hosted-LLM feature stays supported: flip the flag and set
    // LLM_PROVIDER=ollama to bring it all back.
    const enableOllama = props.enableOllama ?? false;
    const ollamaPort = 11434;
    const ollamaModelDirectory = '/efs/ollama-models';
    const ollamaNamespace = 'OllamaMetrics'; // Custom namespace for GPU metrics

    // Create VPC
    const vpc = createPolisVPC(this);

    const alarmTopic = new sns.Topic(this, 'AlarmTopic', {
      displayName: 'Polis Application Alarms',
    });
    alarmTopic.addSubscription(new subscriptions.EmailSubscription('tim@compdemocracy.org'));
    const logGroup = new logs.LogGroup(this, 'LogGroup', {
      retention: logs.RetentionDays.ONE_YEAR,
      removalPolicy: cdk.RemovalPolicy.DESTROY,
    });

    // Create security group
    const {
      webSecurityGroup,
      mathWorkerSecurityGroup,
      delphiSecurityGroup,
      ollamaSecurityGroup,
      efsSecurityGroup,
    } = createSecurityGroups(vpc, this);

    // Ollama/EFS ingress rules (only when the GPU stack is enabled). The empty
    // security groups themselves are left in place (harmless, no rules).
    if (enableOllama) {
      // Allow Delphi -> Ollama
      ollamaSecurityGroup.addIngressRule(
        ec2.Peer.ipv4(vpc.vpcCidrBlock), // Allows traffic from any private IP within the VPC
        ec2.Port.tcp(ollamaPort),
        `Allow NLB traffic on ${ollamaPort} from VPC`
      );
      // Allow Ollama -> EFS
      efsSecurityGroup.addIngressRule(
        ollamaSecurityGroup,
        ec2.Port.tcp(2049), // NFS port
        'Allow NFS from Ollama instances'
      );
    }

    // Conditional SSH Access. Off in production: the instances are reached
    // through Systems Manager (the instance role carries
    // AmazonSSMManagedInstanceCore), and CodeDeploy's agent only connects out.
    // There is no default range: turning SSH on requires naming one.
    if (props.enableSSHAccess) {
      if (!props.sshAllowedIpRange) {
        throw new Error('enableSSHAccess requires sshAllowedIpRange (CDK_SSH_ALLOWED_IP_RANGE)');
      }
      const sshPeer = ec2.Peer.ipv4(props.sshAllowedIpRange);
      webSecurityGroup.addIngressRule(sshPeer, ec2.Port.tcp(22), 'Allow SSH access');
      mathWorkerSecurityGroup.addIngressRule(sshPeer, ec2.Port.tcp(22), 'Allow SSH access');
      delphiSecurityGroup.addIngressRule(sshPeer, ec2.Port.tcp(22), 'Allow SSH access');
      if (enableOllama) {
        ollamaSecurityGroup.addIngressRule(sshPeer, ec2.Port.tcp(22), 'Allow SSH access');
      }
    }

    // The web instances take traffic only from the load balancer: the target
    // group adds "port 80 from the load balancer's security group" below
    // (createALBAndDNS). Nothing else reaches them from outside the VPC; they
    // keep public addresses for outbound traffic only. (The group's
    // description still mentions SSH; changing a description replaces the
    // group, so it is left as is.)


    // --- Key Pairs
    const getKeyPair = (name: string, requestedName?: string): ec2.IKeyPair | undefined => {
      if (!props.enableSSHAccess) return undefined;
      return requestedName
        ? ec2.KeyPair.fromKeyPairName(this, name, requestedName)
        : new ec2.KeyPair(this, name);
    };
    const webKeyPair = getKeyPair('WebKeyPair', props.webKeyPairName);
    const mathWorkerKeyPair = getKeyPair('MathWorkerKeyPair', props.mathWorkerKeyPairName);
    const delphiSmallKeyPair = getKeyPair('DelphiSmallKeyPair', props.delphiSmallKeyPairName);
    const delphiLargeKeyPair = getKeyPair('DelphiLargeKeyPair', props.delphiLargeKeyPairName);
    const ollamaKeyPair = enableOllama ? getKeyPair('OllamaKeyPair', props.ollamaKeyPairName) : undefined;

    const { instanceRole, delphiRole, codeDeployRole, dbBackupLambdaRole } = createRoles(this);

    // --- Queue worker classes (one Auto Scaling group per class of the
    // Postgres job queue; the math-large row is the P-073 large memory class).
    // Off unless synthesized with `-c enableLargeClass=true` (see
    // cdk/workerClasses.ts). Each class has its own instance role; the shared
    // InstanceRole is untouched.
    const workerClasses = largeClassEnabled(this) ? workerClassesSettings(this) : undefined;
    const workerRoles = workerClasses ? createWorkerRoles(this, workerClasses, logGroup) : undefined;
    const workerRoleList = workerRoles ? Object.values(workerRoles) : [];

    // ALB Security Group
    const lbSecurityGroup = new ec2.SecurityGroup(this, 'LBSecurityGroup', {
      vpc,
      description: 'Security group for the load balancer',
      allowAllOutbound: true,
    });
    // 80/443 only from the CDN's ranges, as cdk/cdk.json sets
    // `restrictAlbIngress`; from anywhere without it (cdk/originAccess.ts).
    const albAccess = configureAlbIngress(this, lbSecurityGroup);

    // Create ECR repos
    const { ecrWebRepository, ecrDelphiRepository, ecrMathRepository, imageTagParameter } = createECRRepos(this, instanceRole);
    // The Delphi box's own role pulls the same images (cdk/delphiRole.ts).
    for (const repo of [ecrWebRepository, ecrMathRepository, ecrDelphiRepository]) repo.grantPull(delphiRole);

    // Create DB and related resources
    const {
      dbSubnetGroup,
      db,
      dbSecretArnParam,
      dbHostParam,
      dbPortParam,
      lowStorageAlarm,
      highCpuAlarm,
    } = createDBResources(this, vpc);

    // Delphi DynamoDB tables. Only the P-003 active-work guard is managed here;
    // see cdk/dynamodb.ts for why the other Delphi_* tables are not.
    createDelphiTables(this);

    // --- EFS for Ollama Models (only when the GPU stack is enabled)
    let fileSystem: efs.FileSystem | undefined;
    if (enableOllama) {
      const fileSystemPolicyDocument = new iam.PolicyDocument({
        statements: [
          new iam.PolicyStatement({
            effect: iam.Effect.ALLOW,
            actions: [
              "elasticfilesystem:ClientMount",
              "elasticfilesystem:ClientWrite",
              "elasticfilesystem:ClientRootAccess",
            ],
            principals: [new iam.AnyPrincipal()],
            resources: ["*"], // Applies to the filesystem this policy is attached to
            conditions: {
              Bool: { "elasticfilesystem:AccessedViaMountTarget": "true" }
            }
          })
        ]
      });
      fileSystem = new efs.FileSystem(this, 'OllamaModelFileSystem', {
        vpc,
        encrypted: true,
        lifecyclePolicy: efs.LifecyclePolicy.AFTER_14_DAYS,
        performanceMode: efs.PerformanceMode.GENERAL_PURPOSE,
        throughputMode: efs.ThroughputMode.ELASTIC,
        removalPolicy: cdk.RemovalPolicy.RETAIN,
        securityGroup: efsSecurityGroup,
        vpcSubnets: { subnetGroupName: 'PrivateWithEgress' },
        fileSystemPolicy: fileSystemPolicyDocument,
      });
    }

    // launch templates
    const {
      webLaunchTemplate,
      mathWorkerLaunchTemplate,
      delphiSmallLaunchTemplate,
      delphiLargeLaunchTemplate,
      ollamaLaunchTemplate,
      workerLaunchTemplates
    } = configureLaunchTemplates(this,
      logGroup,
      ollamaNamespace,
      ollamaModelDirectory,
      fileSystem,
      machineImageWeb,
      instanceTypeWeb,
      webSecurityGroup,
      webKeyPair,
      instanceRole,
      machineImageMathWorker,
      instanceTypeMathWorker,
      mathWorkerSecurityGroup,
      mathWorkerKeyPair,
      machineImageDelphiSmall,
      instanceTypeDelphiSmall,
      delphiSmallKeyPair,
      machineImageDelphiLarge,
      instanceTypeDelphiLarge,
      delphiSecurityGroup,
      delphiLargeKeyPair,
      machineImageOllama,
      instanceTypeOllama,
      ollamaKeyPair,
      ollamaSecurityGroup,
      enableOllama,
      workerClasses && workerRoles ? { settings: workerClasses, roles: workerRoles } : undefined,
      delphiRole
    );

    // Auto Scaling Groups and alarms
    const {
      asgOllama,
      asgWeb,
      asgMathWorker,
      asgDelphiSmall,
      asgDelphiLarge,
      workerGroups,
      commonAsgProps
    } = createAutoScalingAndAlarms(
      this,
      vpc,
      instanceRole,
      ollamaLaunchTemplate,
      logGroup,
      fileSystem,
      webLaunchTemplate,
      mathWorkerLaunchTemplate,
      delphiSmallLaunchTemplate,
      delphiLargeLaunchTemplate,
      ollamaNamespace,
      alarmTopic,
      enableOllama,
      workerClasses ? { settings: workerClasses, launchTemplates: workerLaunchTemplates } : undefined
    );
    // The worker groups besides asgDelphiLarge (which the stack already wires).
    const extraWorkerGroups = workerClasses
      ? Object.entries(workerGroups).filter(([name]) => name !== mathLargeRow(workerClasses).name).map(([, g]) => g)
      : [];
    const workerWiring = workerClasses ? { roles: workerRoleList, extraGroups: extraWorkerGroups } : undefined;

    // Create the web target group before CodeDeploy so it can drain web boxes.
    const {
      lb,
      webTargetGroup,
      httpListener,
      httpsListener,
      webScalingPolicy
    } = createALBAndDNS(
      this,
      vpc,
      lbSecurityGroup,
      asgWeb,
      // `-c requireOriginHeader=true` answers 403 to requests without the
      // CDN's origin header (cdk/originAccess.ts). Off by default.
      { openListeners: albAccess.openListeners, originHeader: originHeader(this) }
    );

    // --- DEPLOY STUFF
    const {
      application,
      deploymentBucket,
      deploymentGroup,
      workersDeploymentGroup
    } = createCodedeployConfig(
      this,
      instanceRole,
      asgWeb,
      asgMathWorker,
      asgDelphiSmall,
      asgDelphiLarge,
      codeDeployRole,
      webTargetGroup,
      workerWiring
    );
    // The Delphi box's own role fetches revisions too (cdk/delphiRole.ts).
    deploymentBucket.grantRead(delphiRole);

    // --- Image build box (OFF unless `-c enableBuildBox=true`). The deploy
    // workflow builds every image there; production boxes only pull by digest.
    // See cdk/buildBox.ts.
    if ([true, 'true'].includes(this.node.tryGetContext('enableBuildBox'))) {
      new BuildBox(this, 'BuildBox', {
        vpc,
        deploymentBucket,
        codeDeployApplicationName: application.applicationName,
        codeDeployDeploymentGroupNames: [
          deploymentGroup.deploymentGroupName,
          workersDeploymentGroup.deploymentGroupName,
        ],
        githubRepo: (this.node.tryGetContext('buildBoxGithubRepo') as string | undefined) ?? 'compdemocracy/polis',
        // Must equal the `environment:` and branch of the deploy workflow's jobs.
        githubEnvironment: 'production',
        githubRefs: ['refs/heads/stable'],
      });
    }

    // --- Narrative box (OFF unless `-c enableNarrativeBox=true`): the KMS key
    // that seals owners' model API keys, and the one small box allowed to open
    // them, sized 0 or 1 by the Delphi box's job daemon. See cdk/narrativeBox.ts.
    if (narrativeBoxEnabled(this)) {
      new NarrativeBox(this, 'NarrativeBox', {
        vpc,
        database: db,
        databaseName: 'polisdb',
        delphiRole,
        loginSecretName: (this.node.tryGetContext('narrativeLoginSecretName') as string | undefined)
          ?? NARRATIVE_LOGIN_SECRET_DEFAULT,
        imageDigest: this.node.tryGetContext('narrativeBoxImageDigest') as string | undefined,
      });
    }

    // --- Ollama Network Load Balancer + service-URL secret (only when enabled)
    let ollamaNlb: elbv2.NetworkLoadBalancer | undefined;
    let ollamaServiceSecret: secretsmanager.Secret | undefined;
    if (enableOllama) {
      if (!asgOllama) {
        throw new Error('enableOllama is true but asgOllama was not created');
      }
      // Internal, in Private+Egress
      ollamaNlb = new elbv2.NetworkLoadBalancer(this, 'OllamaNlb', {
        vpc,
        internetFacing: false, // Internal only
        crossZoneEnabled: true,
        vpcSubnets: { subnetType: ec2.SubnetType.PRIVATE_WITH_EGRESS },
      });
      const ollamaListener = ollamaNlb.addListener('OllamaListener', {
        port: ollamaPort,
        protocol: elbv2.Protocol.TCP,
      });
      const ollamaTargetGroup = new elbv2.NetworkTargetGroup(this, 'OllamaTargetGroup', {
        vpc,
        port: ollamaPort,
        protocol: elbv2.Protocol.TCP,
        targetType: elbv2.TargetType.INSTANCE,
        targets: [asgOllama],
        healthCheck: {
          protocol: elbv2.Protocol.TCP,
          interval: cdk.Duration.seconds(30),
          healthyThresholdCount: 2,
          unhealthyThresholdCount: 2,
        },
        deregistrationDelay: cdk.Duration.seconds(60),
      });
      ollamaListener.addTargetGroups('OllamaTg', ollamaTargetGroup);

      // Secret for Ollama NLB endpoint
      ollamaServiceSecret = new secretsmanager.Secret(this, 'OllamaServiceSecret', {
        secretName: '/polis/ollama-service-url',
        description: 'URL for the internal Ollama service endpoint (NLB)',
        // Store the NLB DNS name and port
        secretStringValue: cdk.SecretValue.unsafePlainText(`http://${ollamaNlb.loadBalancerDnsName}:${ollamaPort}`),
      });
      ollamaServiceSecret.grantRead(instanceRole);
      ollamaServiceSecret.grantRead(delphiRole);
    }

    // --- DB Access Rules
    db.connections.allowFrom(asgWeb, ec2.Port.tcp(5432), 'Allow database access from web ASG');
    db.connections.allowFrom(asgMathWorker, ec2.Port.tcp(5432), 'Allow database access from math ASG');
    db.connections.allowFrom(asgDelphiSmall, ec2.Port.tcp(5432), 'Allow database access from Delphi small ASG');
    db.connections.allowFrom(asgDelphiLarge, ec2.Port.tcp(5432), 'Allow database access from Delphi large ASG');
    for (const group of extraWorkerGroups) {
      db.connections.allowFrom(group, ec2.Port.tcp(5432), 'Allow database access from a queue worker group');
    }

    // S3 for DB backups
    const dbBackupBucket = new s3.Bucket(this, 'DBBackupBucket', {
      bucketName: 'polis-db-backups',
      encryption: s3.BucketEncryption.S3_MANAGED,
      blockPublicAccess: s3.BlockPublicAccess.BLOCK_ALL,
      removalPolicy: cdk.RemovalPolicy.DESTROY,
      autoDeleteObjects: true,
    });

    db.secret!.grantRead(dbBackupLambdaRole);
    dbBackupBucket.grantWrite(dbBackupLambdaRole);

    dbBackupLambdaRole.addToPolicy(new iam.PolicyStatement({
        actions: ['ssm:GetParameter'],
        resources: [
          `arn:aws:ssm:${this.region}:${this.account}:parameter/polis/db-secret-arn`,
          `arn:aws:ssm:${this.region}:${this.account}:parameter/polis/db-host`,
          `arn:aws:ssm:${this.region}:${this.account}:parameter/polis/db-port`,
          `arn:aws:ssm:${this.region}:${this.account}:parameter/polis/db-backup-bucket-name`,
        ],
    }));

    dbBackupLambdaRole.addToPolicy(new iam.PolicyStatement({
      actions: ['secretsmanager:GetSecretValue'],
      resources: ['*'],
    }));

    const bucketNameParameter = new ssm.StringParameter(this, 'DBBackupBucketNameParameter', {
      parameterName: '/polis/db-backup-bucket-name',
      stringValue: dbBackupBucket.bucketName,
      description: 'The name of the S3 bucket for database backups',
    });

    dbBackupBucket.grantWrite(dbBackupLambdaRole);

    const lambda = createDBBackupLambda(this, db, vpc, dbBackupBucket, dbBackupLambdaRole);

    new events.Rule(this, 'DBBackupScheduleRule', {
      schedule: events.Schedule.cron({
        minute: '23',
        hour: '0',
        weekDay: 'TUE',
      }),
      targets: [new targets.LambdaFunction(lambda)],
    });

    db.connections.allowFrom(lambda, ec2.Port.tcp(5432), 'Allow connection from backup Lambda');

    // --- Operational alarms (P-031 slice 1).
    // Off unless synthesized with `-c enableAlarms=true -c alarmEmail=...`.
    // Seven alarms on metrics that already exist, one SNS topic, and one
    // CodeDeploy failure rule. Nothing about any existing resource changes
    // except that two db.ts alarms gain a second notification target.
    if (alarmsEnabled(this)) {
      createOperationalAlarms(this, {
        email: requireAlarmEmail(this),
        mathWorkerAsgName: asgMathWorker.autoScalingGroupName,
        database: db,
        loadBalancerFullName: lb.loadBalancerFullName,
        webTargetGroupFullName: webTargetGroup.targetGroupFullName,
        codeDeployApplicationName: application.applicationName,
        codeDeployDeploymentGroupName: deploymentGroup.deploymentGroupName,
        codeDeployWorkerDeploymentGroupName: workersDeploymentGroup.deploymentGroupName,
        // A06 is notBreaching and A07 is ignore, as deployed. The health-pair
        // check reads those settings off the synthesized alarms rather than
        // taking them on trust from here.
        retargetAlarms: [
          { id: 'A06', alarm: highCpuAlarm },
          { id: 'A07', alarm: lowStorageAlarm },
        ],
      });
    }

    // --- Python math poller readiness alarms (P-072). Off unless synthesized
    // with `-c enableMathPollerAlarms=true`: two log metric filters on this
    // log group and two alarms on the application alarm topic. No Lambda.
    if (mathPollerAlarmsEnabled(this)) {
      createMathPollerAlarms(this, { logGroup, alarmTopic });
    }

    // --- Queue worker classes: capacity-line metric filters, exact-capacity
    // step scaling of each class's group, the P-086 alarm table on the
    // application alarm topic. Demand is read from the queue's counts on the
    // small poller's capacity line; no manifest, no Lambda.
    if (workerClasses) {
      createWorkerClasses(this, { groups: workerGroups, logGroup, alarmTopic, settings: workerClasses });
    }

    // --- Ops dashboards (P-074 PR3). Off unless synthesized with
    // `-c enableOpsDashboards=true`: one read-only policy on InstanceRole
    // (CloudWatch metrics/alarms, Auto Scaling, CodeDeploy, Cost Explorer)
    // and IMDS hop limit 2 on the web launch template. No Lambda.
    if (opsDashboardsEnabled(this)) {
      createOpsDashboardsAccess(this, {
        instanceRole,
        webLaunchTemplate,
        codeDeployApplicationName: application.applicationName,
        codeDeployDeploymentGroupName: deploymentGroup.deploymentGroupName,
      });
    }

    // --- Secrets & Dependencies - creates secrets managed in SSM, grants services permission to interact with each other, etc.
    createSecretsAndDependencies(
      this,
      instanceRole,
      db,
      logGroup,
      asgWeb,
      asgMathWorker,
      asgDelphiSmall,
      asgDelphiLarge,
      asgOllama,
      fileSystem,
      workerWiring,
      delphiRole
    );

    // add ECS Fargate service for BYOPD import worker
    new ImportWorkerService(this, 'ImportWorker', {
      vpc: vpc,
      database: db,
      logGroup: logGroup,
    });

    // Off by default. Enabling this requires an image digest and login secret
    // parameters. This task has no writer executable or migration path.
    if (coordinatorInactiveEnabled(this)) {
      new CoordinatorInactiveService(this, 'CoordinatorInactive', { vpc, database: db });
    }

    // --- P-022 E: disposable certification CI worker (OFF by default).
    // Nothing below is synthesized unless `-c enableCiEc2=true` is passed, so a
    // normal deploy is byte-identical to before. See docs/ci-ec2.md.
    if (this.node.tryGetContext('enableCiEc2') === true ||
        this.node.tryGetContext('enableCiEc2') === 'true') {
      const ciArch = (this.node.tryGetContext('ciEc2Arch') as string | undefined) ?? 'arm64';
      const ciAllowedTypes = (this.node.tryGetContext('ciEc2AllowedInstanceTypes') as string | undefined)
        ?? 'r8g.4xlarge,r8g.2xlarge';
      const ciShutdownMinutes = Number(this.node.tryGetContext('ciEc2ShutdownMinutes') ?? 480);
      new CertificationCiEc2(this, 'CertificationCi', {
        vpc,
        githubRepo: (this.node.tryGetContext('ciEc2GithubRepo') as string | undefined) ?? 'compdemocracy/polis',
        // Must equal the `environment:` the workflow job declares. The trust
        // policy admits this subject and nothing else.
        githubEnvironment: (this.node.tryGetContext('ciEc2GithubEnvironment') as string | undefined)
          ?? 'certification-public',
        // The environment-form subject carries no ref and is issued to
        // pull-request jobs too; the `ref` claim is what excludes them.
        githubRefs: ((this.node.tryGetContext('ciEc2Refs') as string | undefined)
          ?? 'refs/heads/edge,refs/heads/stable')
          .split(',').map((r) => r.trim()).filter(Boolean),
        // r8g.4xlarge = 16 vCPU / 128 GiB, the class P-022 E asks for so that a
        // runner OOM cannot be mistaken for a correctness failure.
        instanceType: new ec2.InstanceType(
          (this.node.tryGetContext('ciEc2InstanceType') as string | undefined) ?? 'r8g.4xlarge'),
        cpuType: ciArch === 'arm64'
          ? ec2.AmazonLinuxCpuType.ARM_64
          : ec2.AmazonLinuxCpuType.X86_64,
        // Enforced in IAM, so the workflow's instance-type input cannot select
        // an arbitrary hourly rate.
        allowedInstanceTypes: ciAllowedTypes.split(',').map((t) => t.trim()).filter(Boolean),
        volumeSizeGiB: Number(this.node.tryGetContext('ciEc2VolumeGiB') ?? 200),
        // Generous: the compute budget is 6 h, this is the backstop for a box
        // whose job died without terminating it.
        shutdownMinutes: ciShutdownMinutes,
      });
    }

    // --- Outputs
    new cdk.CfnOutput(this, 'LoadBalancerDNS', { value: lb.loadBalancerDnsName, description: 'Public DNS name of the Application Load Balancer' });
    if (enableOllama && ollamaNlb && ollamaServiceSecret && fileSystem) {
      new cdk.CfnOutput(this, 'OllamaNlbDnsName', { value: ollamaNlb.loadBalancerDnsName, description: 'Internal DNS Name for the Ollama Network Load Balancer'});
      new cdk.CfnOutput(this, 'OllamaServiceSecretArn', { value: ollamaServiceSecret.secretArn, description: 'ARN of the Secret containing the Ollama service URL' });
      new cdk.CfnOutput(this, 'EfsFileSystemId', { value: fileSystem.fileSystemId, description: 'ID of the EFS File System for Ollama models' });
    }
  }
}
